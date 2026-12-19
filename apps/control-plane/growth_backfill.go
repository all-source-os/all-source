package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"os"
	"regexp"
	"sort"
	"strings"
	"time"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// growth-backfill (ADR-027 §3): one-shot growth.signup with backfilled: true
// for every customer tenant that existed before the release. Rerunning it is safe:
// each signup entity takes expected_version 0, so a repeat is a 409.

const growthBackfillCommand = "growth-backfill"

type growthBackfillCounts struct {
	Eligible, Written, AlreadyWritten, Failed int
}

// growthBackfillReport is what a run prints: totals, and the tenant ids per
// class and per exclusion reason, so the owner can read the set before the
// real run.
type growthBackfillReport struct {
	Counts   growthBackfillCounts
	Classes  map[string][]string
	Excluded map[string][]string
}

// Backfill classes and exclusion reasons (ADR-027 §3).
const (
	backfillClassOnboard        = "onboard"
	backfillClassAgent          = "agent"
	backfillClassTrial          = "trial"
	backfillClassOAuthWorkspace = "oauth_workspace"
	backfillClassEmailWorkspace = "email_workspace"
	backfillClassLegacy         = "legacy_workspace"

	backfillExcludedInternal = "internal"
	backfillExcludedDemo     = "demo"
	backfillExcludedNoClass  = "no_class"
)

var trialTenantIDPattern = regexp.MustCompile(`^trial-[0-9a-f]{16}$`)

// growthBackfillClass names the customer class a pre-release tenant belongs
// to, or the reason it is excluded. Rules are tried in order and the first
// match wins: agent and trial come before the legacy email-slug rule because
// an agent named with "@" also gets an "-at-" id.
func growthBackfillClass(t clients.TenantResponse, growthTenant string) (class, method, excluded string) {
	switch {
	case t.ID == growthTenant || t.ID == geoTenantID() || t.ID == "system" || t.ID == "default":
		return "", "", backfillExcludedInternal
	case t.IsDemo:
		return "", "", backfillExcludedDemo
	}
	if email, ok := t.Metadata["email"].(string); ok && strings.TrimSpace(email) != "" {
		return backfillClassOnboard, growth.MethodOnboard, ""
	}
	if agentType, ok := t.Metadata["agent_type"].(string); ok && agentType != "" {
		return backfillClassAgent, growth.MethodAgentRegister, ""
	}
	if isTrial, ok := t.Metadata["is_trial"].(bool); ok && isTrial && trialTenantIDPattern.MatchString(t.ID) {
		return backfillClassTrial, growth.MethodAgentTrial, ""
	}
	if workspaceIDPattern.MatchString(t.ID) {
		return backfillClassOAuthWorkspace, "", ""
	}
	if subject, ok := strings.CutPrefix(t.ID, "email-"); ok && authUserIDPattern.MatchString(subject) && !strings.Contains(t.ID, "-at-") {
		return backfillClassEmailWorkspace, growth.MethodEmail, ""
	}
	if _, hasSubscription := t.Metadata["subscription"]; hasSubscription && strings.Contains(t.ID, "-at-") {
		return backfillClassLegacy, "", ""
	}
	return "", "", backfillExcludedNoClass
}

func growthBackfill(ctx context.Context, tenants []clients.TenantResponse, outbox *usecases.GrowthOutbox, dryRun bool) growthBackfillReport {
	report := growthBackfillReport{Classes: map[string][]string{}, Excluded: map[string][]string{}}
	for _, t := range tenants {
		class, method, excluded := growthBackfillClass(t, outbox.Config().Tenant)
		if class == "" {
			report.Excluded[excluded] = append(report.Excluded[excluded], t.ID)
			continue
		}
		report.Classes[class] = append(report.Classes[class], t.ID)
		report.Counts.Eligible++
		if dryRun {
			continue
		}
		email, _ := t.Metadata["email"].(string) //nolint:errcheck // absent email means no test-domain match
		switch outbox.RecordSignup(ctx, usecases.GrowthSignup{
			TenantID:   t.ID,
			Method:     method,
			Email:      email,
			OccurredAt: t.CreatedAt,
			Backfilled: true,
		}) {
		case usecases.GrowthWritten:
			report.Counts.Written++
		case usecases.GrowthAlreadyWritten:
			report.Counts.AlreadyWritten++
		case usecases.GrowthFailed, usecases.GrowthDisabled:
			report.Counts.Failed++
		}
	}
	return report
}

// reportGrowthBackfill prints totals, then tenant ids per class and per
// exclusion reason. Tenant ids can embed an email slug; this is operator
// console output, never sent anywhere.
func reportGrowthBackfill(w io.Writer, r growthBackfillReport, dryRun bool) {
	c := r.Counts
	_, _ = fmt.Fprintf(w, "growth-backfill: eligible=%d written=%d already_written=%d failed=%d dry_run=%t\n", //nolint:errcheck // operator console output
		c.Eligible, c.Written, c.AlreadyWritten, c.Failed, dryRun)
	for _, group := range []struct {
		label string
		ids   map[string][]string
	}{{"class", r.Classes}, {"excluded", r.Excluded}} {
		keys := make([]string, 0, len(group.ids))
		for k := range group.ids {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			_, _ = fmt.Fprintf(w, "  %s %s (%d): %s\n", group.label, k, len(group.ids[k]), strings.Join(group.ids[k], " ")) //nolint:errcheck // operator console output
		}
	}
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
	report := growthBackfill(ctx, list.Tenants, usecases.NewGrowthOutbox(core, cfg), dryRun)
	reportGrowthBackfill(os.Stdout, report, dryRun)
	if report.Counts.Failed > 0 {
		return 1
	}
	return 0
}
