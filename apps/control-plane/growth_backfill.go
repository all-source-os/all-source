package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"os"
	"strings"
	"time"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// growth-backfill (ADR-027 §3): one-shot growth.signup with backfilled: true
// for every tenant that existed before the release. Rerunning it is safe:
// each signup entity takes expected_version 0, so a repeat is a 409.

const growthBackfillCommand = "growth-backfill"

type growthBackfillCounts struct {
	Eligible, Written, AlreadyWritten, Failed int
}

// growthBackfillEligible excludes the growth, GEO, system and demo tenants and
// any tenant without metadata.email.
func growthBackfillEligible(t clients.TenantResponse, growthTenant string) bool {
	if t.IsDemo || t.ID == growthTenant || t.ID == geoTenantID() || t.ID == "system" {
		return false
	}
	email, ok := t.Metadata["email"].(string)
	return ok && strings.TrimSpace(email) != ""
}

func growthBackfill(ctx context.Context, tenants []clients.TenantResponse, outbox *usecases.GrowthOutbox, dryRun bool) growthBackfillCounts {
	var counts growthBackfillCounts
	for _, t := range tenants {
		if !growthBackfillEligible(t, outbox.Config().Tenant) {
			continue
		}
		counts.Eligible++
		if dryRun {
			continue
		}
		switch outbox.RecordSignup(ctx, usecases.GrowthSignup{
			TenantID:   t.ID,
			OccurredAt: t.CreatedAt,
			Backfilled: true,
		}) {
		case usecases.GrowthWritten:
			counts.Written++
		case usecases.GrowthAlreadyWritten:
			counts.AlreadyWritten++
		case usecases.GrowthFailed, usecases.GrowthDisabled:
			counts.Failed++
		}
	}
	return counts
}

func reportGrowthBackfill(w io.Writer, c growthBackfillCounts, dryRun bool) {
	_, _ = fmt.Fprintf(w, "growth-backfill: eligible=%d written=%d already_written=%d failed=%d dry_run=%t\n", //nolint:errcheck // operator console output
		c.Eligible, c.Written, c.AlreadyWritten, c.Failed, dryRun)
}

func parseGrowthBackfillArgs(args []string) (bool, error) {
	fs := flag.NewFlagSet(growthBackfillCommand, flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	dryRun := fs.Bool("dry-run", false, "print counts only")
	if err := fs.Parse(args); err != nil {
		return false, err
	}
	if fs.NArg() > 0 {
		return false, errors.New("unexpected arguments")
	}
	return *dryRun, nil
}

// runGrowthBackfill is the subcommand entry point; it returns the exit code.
func runGrowthBackfill(ctx context.Context, args []string) int {
	dryRun, err := parseGrowthBackfillArgs(args)
	if err != nil {
		log.Printf("%s: %v (usage: %s [--dry-run])", growthBackfillCommand, err, growthBackfillCommand)
		return 2
	}
	cfg, ok := usecases.GrowthConfigFromEnv()
	if !ok {
		return 1
	}
	coreURL := os.Getenv("CORE_SERVICE_URL")
	if coreURL == "" {
		coreURL = CoreServiceURL
	}
	token, err := signServiceToken(os.Getenv("JWT_SECRET"))
	if err != nil {
		log.Printf("%s: %v", growthBackfillCommand, err)
		return 1
	}
	core := clients.NewCoreClientWithJWT(coreURL, token)
	ctx, cancel := context.WithTimeout(ctx, 4*time.Minute)
	defer cancel()
	list, err := core.ListTenants(ctx)
	if err != nil {
		log.Printf("%s: tenant list failed: %v", growthBackfillCommand, err)
		return 1
	}
	counts := growthBackfill(ctx, list.Tenants, usecases.NewGrowthOutbox(core, cfg), dryRun)
	reportGrowthBackfill(os.Stdout, counts, dryRun)
	if counts.Failed > 0 {
		return 1
	}
	return 0
}
