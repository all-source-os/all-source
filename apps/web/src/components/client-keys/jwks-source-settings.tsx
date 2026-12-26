"use client";

import { Button, Card, CardContent, Input, Label } from "@allsource/ui";
import { Globe, Loader2, RefreshCw } from "lucide-react";
import { useEffect, useState } from "react";
import useSWR from "swr";
import { LoadError } from "@/components/dashboard/load-error";
import {
  CLIENT_KEY_SCOPES,
  deleteSource,
  getSource,
  type JwksSource,
  type SourceProposal,
  type SyncStatus,
  saveSource,
  syncOutcomeText,
  syncSource,
  validJwksUri,
} from "@/lib/client-keys";
import { ProposedBanner } from "./proposed-banner";

const SOURCE_SWR = "/api/client-keys/source";

function formatDate(iso?: string) {
  if (!iso) return "—";
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? "—" : date.toLocaleString();
}

function StatusLine({ status }: { status: SyncStatus | null }) {
  if (!status) return <p className="text-sm text-muted-foreground">Not synced yet.</p>;
  const counts = [
    status.registered.length && `${status.registered.length} added`,
    status.revoked.length && `${status.revoked.length} revoked`,
    status.deferred.length && `${status.deferred.length} waiting for a later sync`,
    status.skipped && `${status.skipped} skipped (not ES256 signing keys)`,
  ].filter(Boolean);
  return (
    <div className="text-sm" data-testid="jwks-sync-status">
      <p>
        <span className="font-medium">{syncOutcomeText(status.outcome)}</span>
        {status.at ? ` · ${formatDate(status.at)}` : ""}
      </p>
      {counts.length > 0 && <p className="text-muted-foreground">{counts.join(", ")}</p>}
      {status.nextDueAt && (
        <p className="text-muted-foreground">Next scheduled sync: {formatDate(status.nextDueAt)}</p>
      )}
    </div>
  );
}

export function JwksSourceSettings({
  proposal,
  onSaved,
  onSynced,
}: {
  proposal?: SourceProposal;
  onSaved?: () => unknown;
  onSynced: () => unknown;
}) {
  const { data, error, isLoading, mutate } = useSWR(SOURCE_SWR, getSource, {
    revalidateOnFocus: false,
    shouldRetryOnError: false,
  });
  const [proposed, setProposed] = useState(!!proposal);
  const [uri, setUri] = useState(proposal?.jwks_uri ?? "");
  const [clientId, setClientId] = useState(proposal?.client_id ?? "");
  const [scopes, setScopes] = useState<string[]>(proposal?.scopes ?? ["events:read"]);
  const [revokeMissing, setRevokeMissing] = useState(proposal?.revoke_missing ?? false);
  const [busy, setBusy] = useState<"save" | "sync" | "delete" | null>(null);
  const [actionError, setActionError] = useState("");
  const [syncStatus, setSyncStatus] = useState<SyncStatus | null>(null);

  const fillFromSource = (source: JwksSource | null) => {
    setUri(source?.jwks_uri ?? "");
    setClientId(source?.client_id ?? "");
    setScopes(source?.scopes ?? ["events:read"]);
    setRevokeMissing(source?.revoke_missing ?? false);
  };

  useEffect(() => {
    // A proposal stays in the form until the owner saves or discards it.
    if (!data?.source || proposed) return;
    setUri(data.source.jwks_uri);
    setClientId(data.source.client_id);
    setScopes(data.source.scopes);
    setRevokeMissing(data.source.revoke_missing);
  }, [data?.source, proposed]);

  const run = async (kind: "save" | "sync" | "delete", action: () => Promise<unknown>) => {
    setBusy(kind);
    setActionError("");
    try {
      await action();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : "The change was not saved. Try again.");
    }
    setBusy(null);
  };

  const save = () =>
    run("save", async () => {
      const saved = await saveSource({
        jwks_uri: uri.trim(),
        client_id: clientId.trim(),
        scopes: CLIENT_KEY_SCOPES.filter((scope) => scopes.includes(scope)),
        revoke_missing: revokeMissing,
      });
      setSyncStatus(null);
      setProposed(false);
      await onSaved?.();
      await mutate(saved, { revalidate: true });
    });

  const sync = () =>
    run("sync", async () => {
      setSyncStatus(await syncSource());
      await Promise.all([mutate(), onSynced()]);
    });

  const remove = () =>
    run("delete", async () => {
      await deleteSource();
      setUri("");
      setClientId("");
      setScopes(["events:read"]);
      setRevokeMissing(false);
      setSyncStatus(null);
      await mutate({ source: null, status: null }, { revalidate: false });
    });

  const configured = !!data?.source;
  const ready = !busy && validJwksUri(uri.trim()) && clientId.trim() !== "" && scopes.length > 0;

  return (
    <Card>
      <CardContent className="space-y-4 p-5">
        <div className="flex items-start gap-2">
          <Globe className="mt-0.5 h-4 w-4 text-muted-foreground" aria-hidden="true" />
          <div>
            <h2 className="font-semibold">JWKS source</h2>
            <p className="text-sm text-muted-foreground">
              Publish your public keys at an https URL and AllSource registers each new signing key
              from it every hour. Requests are always checked against the registered keys, never
              against the URL.
            </p>
          </div>
        </div>
        {error ? (
          <LoadError
            title="JWKS source could not be loaded"
            message={error instanceof Error ? error.message : undefined}
            onRetry={() => mutate()}
          />
        ) : isLoading ? (
          <div className="h-4 animate-pulse rounded bg-muted" />
        ) : (
          <>
            {proposed && (
              <ProposedBanner
                action={configured ? "Save source" : "Add source"}
                onDiscard={() => {
                  setProposed(false);
                  fillFromSource(data?.source ?? null);
                }}
              />
            )}
            {proposed && configured && data?.source && (
              <p
                className="text-sm text-amber-700 dark:text-amber-400"
                data-testid="proposal-replaces"
              >
                Saving replaces the current source,{" "}
                <span className="break-all font-mono">{data.source.jwks_uri}</span>.
              </p>
            )}
            <div className="space-y-1.5">
              <Label htmlFor="jwks-uri">JWKS URL</Label>
              <Input
                id="jwks-uri"
                value={uri}
                onChange={(e) => setUri(e.target.value)}
                placeholder="https://auth.example.com/.well-known/jwks.json"
                autoComplete="off"
              />
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="jwks-client-id">Client id for keys from this URL</Label>
              <Input
                id="jwks-client-id"
                value={clientId}
                onChange={(e) => setClientId(e.target.value)}
                placeholder="billing-worker"
                autoComplete="off"
              />
            </div>
            <fieldset className="space-y-1.5">
              <legend className="text-sm font-medium">Scopes</legend>
              <div className="flex flex-wrap gap-3">
                {CLIENT_KEY_SCOPES.map((scope) => (
                  <label key={scope} className="flex items-center gap-1.5 font-mono text-xs">
                    <input
                      type="checkbox"
                      checked={scopes.includes(scope)}
                      onChange={() =>
                        setScopes((current) =>
                          current.includes(scope)
                            ? current.filter((s) => s !== scope)
                            : [...current, scope]
                        )
                      }
                    />
                    {scope}
                  </label>
                ))}
              </div>
            </fieldset>
            <label className="flex items-start gap-2 text-sm">
              <input
                type="checkbox"
                className="mt-1"
                checked={revokeMissing}
                onChange={(e) => setRevokeMissing(e.target.checked)}
              />
              <span>
                Revoke a key when it disappears from the URL. A revoked key can never be registered
                again, so a key dropped by mistake must be replaced with a new one.
              </span>
            </label>
            {configured && <StatusLine status={syncStatus ?? data?.status ?? null} />}
            {actionError && (
              <p role="alert" className="text-sm text-destructive">
                {actionError}
              </p>
            )}
            <div className="flex flex-wrap gap-2">
              <Button onClick={save} disabled={!ready}>
                {busy === "save" ? (
                  <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                ) : configured ? (
                  "Save source"
                ) : (
                  "Add source"
                )}
              </Button>
              {configured && (
                <>
                  <Button variant="outline" onClick={sync} disabled={!!busy}>
                    <RefreshCw
                      className={`mr-1.5 h-4 w-4 ${busy === "sync" ? "animate-spin" : ""}`}
                      aria-hidden="true"
                    />
                    Sync now
                  </Button>
                  <Button variant="ghost" onClick={remove} disabled={!!busy}>
                    Remove source
                  </Button>
                </>
              )}
            </div>
            {configured && (
              <p className="text-xs text-muted-foreground">
                Removing the source stops syncing. Keys it already registered stay active until you
                revoke them.
              </p>
            )}
          </>
        )}
      </CardContent>
    </Card>
  );
}
