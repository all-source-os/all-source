"use client";

import {
  Badge,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Label,
  Skeleton,
} from "@allsource/ui";
import { Link2, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import {
  CLIENT_KEY_SCOPES,
  type ClientKeySourceView,
  type ClientKeySyncResult,
  deleteClientKeySource,
  fetchClientKeySource,
  setClientKeySource,
  syncClientKeySource,
} from "@/lib/tenants-api";

/**
 * The tenant service's JWKS URL (ADR-022 §3). The Control Plane fetches it
 * every hour and registers its P-256 keys as client keys with the role
 * and scopes set here. Procedure: docs/guides/REGISTERED_CLIENT_KEYS.md.
 */

function formatDateTime(iso?: string): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "—";
  return d.toLocaleString("en-US", {
    year: "numeric",
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

const OUTCOME_TEXT: Record<string, string> = {
  ok: "Synced",
  deferred: "Partly synced: more keys than the write allowance; the rest follow on the next sync",
  fetch_failed: "Could not fetch the JWKS document",
  address_refused: "The JWKS host resolves to a private address",
  private_key_published: "The JWKS document publishes a private key; nothing was registered",
  invalid_document: "The JWKS document is not a valid key set",
  too_large: "The JWKS document is larger than the Control Plane accepts",
  key_history_full: "The tenant's key history is full",
  key_write_rate: "Key write allowance used up; retry later",
  authority_conflict: "Another writer changed the keys during the sync; retry",
  authority_unavailable: "The key store was unavailable; retry",
  authority_invalid: "The key store answered something unexpected",
};

function outcomeText(outcome?: string): string {
  if (!outcome) return "Not synced yet";
  return OUTCOME_TEXT[outcome] ?? "Sync did not finish; the outcome code is shown beside it";
}

function SyncSummary({ result }: { result: ClientKeySyncResult }) {
  const count = (list?: unknown[]) => list?.length ?? 0;
  return (
    <div className="space-y-1 text-sm" data-testid="client-key-source-last-sync">
      <p>
        <Badge variant={result.outcome === "ok" ? "default" : "outline"} className="mr-2">
          {result.outcome ?? "unknown"}
        </Badge>
        {outcomeText(result.outcome)} at {formatDateTime(result.at)}.
      </p>
      <p className="text-xs text-muted-foreground">
        {count(result.kids)} keys published, {count(result.registered)} registered,{" "}
        {count(result.revoked)} revoked, {count(result.deferred)} deferred, {count(result.skipped)}{" "}
        skipped.
      </p>
    </div>
  );
}

const DEFAULT_SCOPES = ["events:read"];

export function ClientKeySourcePanel({
  tenantId,
  onKeysChanged,
}: {
  tenantId: string;
  onKeysChanged?: () => void;
}) {
  const [view, setView] = useState<ClientKeySourceView | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [isLoading, setIsLoading] = useState(true);

  const [jwksUri, setJwksUri] = useState("");
  const [clientId, setClientId] = useState("");
  const [scopes, setScopes] = useState<string[]>(DEFAULT_SCOPES);
  const [revokeMissing, setRevokeMissing] = useState(false);
  const [busy, setBusy] = useState<"save" | "sync" | "stop" | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const load = useCallback(async () => {
    setIsLoading(true);
    try {
      const next = await fetchClientKeySource(tenantId);
      setView(next);
      setLoadError(null);
      if (next.source) {
        setJwksUri(next.source.jwks_uri);
        setClientId(next.source.client_id);
        setScopes(next.source.scopes.length > 0 ? next.source.scopes : DEFAULT_SCOPES);
        setRevokeMissing(next.source.revoke_missing);
      }
    } catch (err) {
      setView(null);
      setLoadError(err instanceof Error ? err.message : "Failed to load JWKS source");
    } finally {
      setIsLoading(false);
    }
  }, [tenantId]);

  useEffect(() => {
    load();
  }, [load]);

  const toggleScope = (scope: string) => {
    setScopes((current) =>
      current.includes(scope) ? current.filter((s) => s !== scope) : [...current, scope]
    );
  };

  const run = async (kind: "save" | "sync" | "stop", action: () => Promise<string>) => {
    setBusy(kind);
    setActionError(null);
    setNotice(null);
    try {
      setNotice(await action());
      await load();
      onKeysChanged?.();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : `Failed to ${kind} JWKS source`);
    } finally {
      setBusy(null);
    }
  };

  const save = () =>
    run("save", async () => {
      await setClientKeySource(tenantId, {
        jwks_uri: jwksUri.trim(),
        client_id: clientId.trim(),
        scopes: CLIENT_KEY_SCOPES.filter((s) => scopes.includes(s)),
        revoke_missing: revokeMissing,
      });
      return "Saved. The next sync reads the whole document; press Sync now to run it at once.";
    });

  const syncNow = () =>
    run("sync", async () => {
      const status = await syncClientKeySource(tenantId);
      return outcomeText(status.last?.outcome);
    });

  const stop = () =>
    run("stop", async () => {
      await deleteClientKeySource(tenantId);
      setJwksUri("");
      setClientId("");
      setScopes(DEFAULT_SCOPES);
      setRevokeMissing(false);
      return "Stopped. Keys this source registered stay active until revoked below.";
    });

  const source = view?.source ?? null;
  const last = view?.status?.last ?? null;
  const saveReady =
    busy === null && jwksUri.trim() !== "" && clientId.trim() !== "" && scopes.length > 0;

  return (
    <Card data-testid="tenant-client-key-source-card">
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Link2 className="h-5 w-5" />
          JWKS source
        </CardTitle>
        <CardDescription>
          The tenant service publishes its public keys at an https URL; the Control Plane fetches it
          every hour and registers each P-256 key as a client key with the client id and scopes
          below.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-6">
        {isLoading && !view ? (
          <div className="space-y-2" data-testid="client-key-source-loading">
            <Skeleton className="h-8 w-full" />
          </div>
        ) : loadError ? (
          <div className="space-y-2" data-testid="client-key-source-error">
            <p className="text-sm text-red-500">{loadError}</p>
            <Button
              variant="outline"
              size="sm"
              onClick={load}
              data-testid="client-key-source-retry-btn"
            >
              Retry
            </Button>
          </div>
        ) : source ? (
          <section
            className="space-y-2 rounded-md border p-3"
            data-testid="client-key-source-current"
          >
            <p className="text-sm">
              <span className="font-mono break-all">{source.jwks_uri}</span>
            </p>
            <p className="text-xs text-muted-foreground">
              Client <span className="font-mono">{source.client_id}</span>,{" "}
              {source.revoke_missing ? "revokes keys that leave the document" : "never revokes"}.
              Set by {source.updated_by || "—"} on {formatDateTime(source.updated_at)}.
            </p>
            {last ? (
              <SyncSummary result={last} />
            ) : (
              <p
                className="text-sm text-muted-foreground"
                data-testid="client-key-source-never-synced"
              >
                Not synced yet. Next scheduled sync after{" "}
                {formatDateTime(view?.status?.next_due_at)}.
              </p>
            )}
          </section>
        ) : (
          <p className="text-sm text-muted-foreground" data-testid="client-key-source-empty">
            No JWKS source. Keys are registered one at a time below.
          </p>
        )}

        {!loadError && (
          <section className="space-y-3" data-testid="client-key-source-form">
            <div className="space-y-1.5">
              <Label htmlFor="client-key-source-uri" className="text-xs text-muted-foreground">
                JWKS URL (https)
              </Label>
              <Input
                id="client-key-source-uri"
                value={jwksUri}
                onChange={(e) => setJwksUri(e.target.value)}
                placeholder="https://service.example.com/.well-known/jwks.json"
                autoComplete="off"
                data-testid="client-key-source-uri"
              />
            </div>
            <div className="space-y-1.5">
              <Label
                htmlFor="client-key-source-client-id"
                className="text-xs text-muted-foreground"
              >
                Client id (the token&apos;s iss)
              </Label>
              <Input
                id="client-key-source-client-id"
                value={clientId}
                onChange={(e) => setClientId(e.target.value)}
                placeholder="billing-worker"
                autoComplete="off"
                data-testid="client-key-source-client-id"
              />
            </div>
            <div className="space-y-1.5">
              <p className="text-xs text-muted-foreground">Scopes</p>
              <div className="flex flex-wrap gap-2" data-testid="client-key-source-scopes">
                {CLIENT_KEY_SCOPES.map((scope) => {
                  const selected = scopes.includes(scope);
                  return (
                    <Button
                      key={scope}
                      type="button"
                      size="sm"
                      variant={selected ? "default" : "outline"}
                      aria-pressed={selected}
                      onClick={() => toggleScope(scope)}
                      className="font-mono text-xs"
                      data-testid={`client-key-source-scope-${scope}`}
                    >
                      {scope}
                    </Button>
                  );
                })}
              </div>
            </div>
            <label className="flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                checked={revokeMissing}
                onChange={(e) => setRevokeMissing(e.target.checked)}
                data-testid="client-key-source-revoke-missing"
              />
              Revoke a key once it leaves the document
            </label>
            <div className="flex flex-wrap gap-2">
              <Button onClick={save} disabled={!saveReady} data-testid="client-key-source-save-btn">
                {busy === "save" ? "Saving…" : source ? "Update source" : "Set source"}
              </Button>
              {source && (
                <>
                  <Button
                    variant="outline"
                    onClick={syncNow}
                    disabled={busy !== null}
                    data-testid="client-key-source-sync-btn"
                  >
                    <RefreshCw className="mr-2 h-4 w-4" />
                    {busy === "sync" ? "Syncing…" : "Sync now"}
                  </Button>
                  <Button
                    variant="outline"
                    onClick={stop}
                    disabled={busy !== null}
                    data-testid="client-key-source-stop-btn"
                  >
                    {busy === "stop" ? "Stopping…" : "Stop"}
                  </Button>
                </>
              )}
            </div>
            {actionError && (
              <p className="text-sm text-red-500" data-testid="client-key-source-action-error">
                {actionError}
              </p>
            )}
            {notice && (
              <p className="text-sm text-muted-foreground" data-testid="client-key-source-notice">
                {notice}
              </p>
            )}
          </section>
        )}
      </CardContent>
    </Card>
  );
}
