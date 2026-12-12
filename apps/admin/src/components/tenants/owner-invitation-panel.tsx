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
import { UserPlus } from "lucide-react";
import { useState } from "react";
import {
  issueOwnerInvitation,
  type OwnerInvitation,
  withdrawOwnerInvitations,
} from "@/lib/tenants-api";

/**
 * Operator-issued owner invitation for a tenant with no team administrator
 * (placeholder-email onboarding, legacy email-slug workspaces). The Control
 * Plane refuses with team_has_admin when the tenant already has one.
 */
export function OwnerInvitationPanel({ tenantId }: { tenantId: string }) {
  const [email, setEmail] = useState("");
  const [busy, setBusy] = useState<"issue" | "withdraw" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [invitation, setInvitation] = useState<OwnerInvitation | null>(null);
  const [withdrawn, setWithdrawn] = useState<number | null>(null);

  const issue = async () => {
    setBusy("issue");
    setError(null);
    setWithdrawn(null);
    try {
      setInvitation(await issueOwnerInvitation(tenantId, email));
      setEmail("");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to issue owner invitation");
    } finally {
      setBusy(null);
    }
  };

  const withdraw = async () => {
    setBusy("withdraw");
    setError(null);
    try {
      setWithdrawn(await withdrawOwnerInvitations(tenantId));
      setInvitation(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to withdraw owner invitations");
    } finally {
      setBusy(null);
    }
  };

  const validEmail = /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email.trim());

  return (
    <Card data-testid="tenant-owner-invitation-card">
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <UserPlus className="h-5 w-5" />
          Owner invitation
        </CardTitle>
        <CardDescription>
          For a tenant with no team administrator. The invitee signs in with a provider-verified
          email matching this address and joins as admin, which lets them manage client keys. The
          code is valid for 72 hours and shown once; send it to them yourself.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-3">
        <div className="flex flex-col gap-2 sm:flex-row sm:items-end">
          <div className="flex-1 space-y-1.5">
            <Label htmlFor="owner-invitation-email" className="text-xs text-muted-foreground">
              New owner email
            </Label>
            <Input
              id="owner-invitation-email"
              type="email"
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              placeholder="owner@example.com"
              autoComplete="off"
              data-testid="owner-invitation-email"
            />
          </div>
          <Button
            onClick={issue}
            disabled={!validEmail || busy !== null}
            data-testid="owner-invitation-issue-btn"
          >
            {busy === "issue" ? "Issuing…" : "Issue invitation"}
          </Button>
          <Button
            variant="outline"
            onClick={withdraw}
            disabled={busy !== null}
            data-testid="owner-invitation-withdraw-btn"
          >
            {busy === "withdraw" ? "Withdrawing…" : "Withdraw pending"}
          </Button>
        </div>
        {error && (
          <p className="text-sm text-red-500" data-testid="owner-invitation-error">
            {error}
          </p>
        )}
        {invitation && (
          <div
            className="space-y-1 rounded-md border p-3 text-sm"
            data-testid="owner-invitation-result"
          >
            <p>
              Invitation for <strong>{invitation.email}</strong>, expires {invitation.expires_at}.
              The invitee pastes this code under Team → Join workspace in the dashboard.
            </p>
            <Input
              readOnly
              value={invitation.token}
              aria-label="Owner invitation code"
              className="font-mono text-xs"
              data-testid="owner-invitation-token"
            />
          </div>
        )}
        {withdrawn !== null && (
          <p className="text-sm text-muted-foreground" data-testid="owner-invitation-withdrawn">
            {withdrawn === 0
              ? "No pending owner invitations."
              : `Withdrew ${withdrawn} pending owner invitation${withdrawn === 1 ? "" : "s"}.`}
          </p>
        )}
      </CardContent>
    </Card>
  );
}
