"use client";

import {
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Label,
} from "@allsource/ui";
import { Gauge } from "lucide-react";
import { useState } from "react";
import {
  egressGbToBytes,
  PLAN_TIERS,
  planNeedsEgressAllowance,
  setTenantPlan,
  type TenantPlan,
} from "@/lib/tenants-api";

/**
 * Operator plan assignment for a tenant no billing provider manages, such as
 * one created from this dashboard. Core funds reads from the plan; enterprise
 * has no plan allowance, so it needs an explicit monthly egress allowance.
 */
export function PlanPanel({
  tenantId,
  currentTier,
  onSaved,
}: {
  tenantId: string;
  currentTier?: string;
  onSaved: () => Promise<void>;
}) {
  const initial = PLAN_TIERS.find((tier) => tier === currentTier) ?? "free";
  const [tier, setTier] = useState<TenantPlan>(initial);
  const [egressGb, setEgressGb] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);

  const needsAllowance = planNeedsEgressAllowance(tier);
  const egressBytes = needsAllowance ? egressGbToBytes(egressGb) : undefined;
  const egressProblem = typeof egressBytes === "string" && egressGb !== "" ? egressBytes : null;
  const canSave = !busy && (!needsAllowance || typeof egressBytes === "number");

  const save = async () => {
    setBusy(true);
    setError(null);
    setSaved(false);
    try {
      await setTenantPlan(tenantId, {
        tier,
        egressIncludedBytes: typeof egressBytes === "number" ? egressBytes : undefined,
      });
      setSaved(true);
      await onSaved();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to set plan");
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card data-testid="tenant-plan-card">
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Gauge className="h-5 w-5" />
          Plan
        </CardTitle>
        <CardDescription>
          Sets the tenant&apos;s plan without a checkout. Quotas follow the plan. Enterprise needs a
          monthly egress allowance; the other plans carry their own.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-3">
        <div className="flex flex-col gap-2 sm:flex-row sm:items-end">
          <div className="space-y-1.5">
            <Label htmlFor="tenant-plan-tier" className="text-xs text-muted-foreground">
              Plan
            </Label>
            <select
              id="tenant-plan-tier"
              value={tier}
              onChange={(e) => setTier(e.target.value as TenantPlan)}
              className="flex h-9 rounded-md border border-input bg-background px-3 py-1 text-sm capitalize ring-offset-background focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              data-testid="tenant-plan-tier"
            >
              {PLAN_TIERS.map((option) => (
                <option key={option} value={option}>
                  {option}
                </option>
              ))}
            </select>
          </div>
          {needsAllowance && (
            <div className="flex-1 space-y-1.5">
              <Label htmlFor="tenant-plan-egress" className="text-xs text-muted-foreground">
                Egress allowance (GB per month)
              </Label>
              <Input
                id="tenant-plan-egress"
                inputMode="numeric"
                value={egressGb}
                onChange={(e) => setEgressGb(e.target.value)}
                placeholder="100"
                autoComplete="off"
                data-testid="tenant-plan-egress"
              />
            </div>
          )}
          <Button onClick={save} disabled={!canSave} data-testid="tenant-plan-save-btn">
            {busy ? "Saving…" : "Set plan"}
          </Button>
        </div>
        {egressProblem && (
          <p className="text-sm text-red-500" data-testid="tenant-plan-egress-problem">
            {egressProblem}
          </p>
        )}
        {error && (
          <p className="text-sm text-red-500" data-testid="tenant-plan-error">
            {error}
          </p>
        )}
        {saved && !error && (
          <p className="text-sm text-muted-foreground" data-testid="tenant-plan-saved">
            Plan set to {tier}.
          </p>
        )}
      </CardContent>
    </Card>
  );
}
