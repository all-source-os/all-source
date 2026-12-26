"use client";

import { Badge, Button, Card, CardContent, Input, Label, Textarea } from "@allsource/ui";
import { AlertTriangle, Bot, Check, KeyRound, Loader2, Lock, Plus, Trash2 } from "lucide-react";
import { useMemo, useState } from "react";
import useSWR from "swr";
import { LoadError } from "@/components/dashboard/load-error";
import {
  CLIENT_KEY_SCOPES,
  type ClientKey,
  ClientKeyError,
  HISTORY_BUDGET,
  type KeyProposal,
  keyState,
  listClientKeys,
  type Proposal,
  parseProposal,
  parsePublicJwk,
  type RegisterResult,
  type RevokeResult,
  registerClientKey,
  revokeClientKey,
  sourceLabel,
} from "@/lib/client-keys";
import { JwksSourceSettings } from "./jwks-source-settings";
import { KeypairGuide } from "./keypair-guide";
import { ProposedBanner } from "./proposed-banner";

export const CLIENT_KEYS_SWR = "/api/client-keys";

function formatDate(iso?: string) {
  if (!iso) return "—";
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? "—" : date.toLocaleString();
}

function shortKid(kid: string) {
  return `${kid.slice(0, 10)}…`;
}

type Revoke = { key: ClientKey; cascade: boolean };

type ParsedProposal = { proposal: Proposal | null; error: string };

function readProposal(param?: string | null): ParsedProposal {
  if (!param) return { proposal: null, error: "" };
  try {
    return { proposal: parseProposal(param), error: "" };
  } catch (err) {
    return {
      proposal: null,
      error: err instanceof Error ? err.message : "The proposal link is damaged.",
    };
  }
}

/** Drops ?propose= so a reload does not fill the form again. */
function clearProposalParam() {
  if (typeof window === "undefined") return;
  const url = new URL(window.location.href);
  if (!url.searchParams.has("propose")) return;
  url.searchParams.delete("propose");
  window.history.replaceState(null, "", url.pathname + url.search + url.hash);
}

export function ClientKeysManager({ proposal: proposalParam }: { proposal?: string | null } = {}) {
  const parsed = useMemo(() => readProposal(proposalParam), [proposalParam]);
  const { data, error, isLoading, mutate } = useSWR(CLIENT_KEYS_SWR, listClientKeys, {
    revalidateOnFocus: false,
    shouldRetryOnError: false,
  });
  const [revoke, setRevoke] = useState<Revoke | null>(null);
  const [revokeBusy, setRevokeBusy] = useState(false);
  const [revokeError, setRevokeError] = useState("");
  const [revokeResult, setRevokeResult] = useState<RevokeResult | null>(null);

  if (error instanceof ClientKeyError && error.code === "owner_required") {
    return (
      <Card role="status">
        <CardContent className="flex items-start gap-4 p-5">
          <Lock className="h-5 w-5 shrink-0 text-muted-foreground" aria-hidden="true" />
          <div>
            <p className="font-medium">Client keys are managed by the workspace owner</p>
            <p className="mt-1 text-sm text-muted-foreground">{error.message}</p>
          </div>
        </CardContent>
      </Card>
    );
  }
  if (error) {
    return (
      <LoadError
        title="Client keys could not be loaded"
        message={error instanceof Error ? error.message : undefined}
        onRetry={() => mutate()}
      />
    );
  }

  const keys = data?.keys ?? [];
  const eventCount = data?.eventCount ?? 0;
  const byKid = new Map(keys.map((key) => [key.kid, key]));

  const confirmRevoke = async () => {
    if (!revoke) return;
    setRevokeBusy(true);
    setRevokeError("");
    try {
      setRevokeResult(await revokeClientKey(revoke.key.kid, revoke.cascade));
      setRevoke(null);
      await mutate();
    } catch (err) {
      setRevokeError(err instanceof Error ? err.message : "The key was not revoked. Try again.");
    }
    setRevokeBusy(false);
  };

  return (
    <div className="space-y-6">
      <Card>
        <CardContent className="flex flex-col gap-2 p-4 sm:flex-row sm:items-center sm:justify-between">
          <div>
            <p className="font-medium">Key history</p>
            <p className="text-sm text-muted-foreground">
              Each registration and revocation is kept for good. Self-serve changes stop at{" "}
              {HISTORY_BUDGET} entries; revocations keep working past it.
            </p>
          </div>
          <p className="text-sm font-medium tabular-nums" data-testid="client-key-budget">
            {isLoading ? "—" : `${eventCount} of ${HISTORY_BUDGET} entries used`}
          </p>
        </CardContent>
      </Card>

      {revokeResult && (
        <Card className="border-green-500/30 bg-green-500/5" role="status">
          <CardContent className="space-y-1 p-4 text-sm">
            <p className="flex items-center gap-2 font-medium">
              <Check className="h-4 w-4 text-green-600" aria-hidden="true" />
              {revokeResult.already_revoked
                ? `Key ${shortKid(revokeResult.kid)} was already revoked.`
                : `Key ${shortKid(revokeResult.kid)} revoked.`}
            </p>
            {revokeResult.cascaded.length > 0 && (
              <p className="text-muted-foreground">
                Also revoked {revokeResult.cascaded.length} successor
                {revokeResult.cascaded.length === 1 ? "" : "s"}:{" "}
                <span className="font-mono">{revokeResult.cascaded.join(", ")}</span>
              </p>
            )}
            <Button size="sm" variant="ghost" onClick={() => setRevokeResult(null)}>
              Dismiss
            </Button>
          </CardContent>
        </Card>
      )}

      {parsed.error && (
        <Card className="border-destructive/30 bg-destructive/5" role="alert">
          <CardContent className="flex items-start gap-3 p-4 text-sm">
            <Bot className="h-4 w-4 shrink-0 text-destructive" aria-hidden="true" />
            <div>
              <p className="font-medium">The link from your agent was not used</p>
              <p className="mt-1 text-muted-foreground">
                {parsed.error} Nothing was filled in or registered.
              </p>
            </div>
          </CardContent>
        </Card>
      )}

      <KeyList
        keys={keys}
        isLoading={isLoading}
        byKid={byKid}
        onRevoke={(key, cascade) => {
          setRevokeError("");
          setRevoke({ key, cascade });
        }}
      />

      <RegisterForm
        proposal={parsed.proposal?.kind === "client_key" ? parsed.proposal : undefined}
        onRegistered={() => {
          clearProposalParam();
          return mutate();
        }}
      />

      <JwksSourceSettings
        proposal={parsed.proposal?.kind === "jwks_source" ? parsed.proposal : undefined}
        onSaved={clearProposalParam}
        onSynced={() => mutate()}
      />

      {revoke && (
        <div className="fixed inset-0 z-50 flex items-center justify-center">
          <button
            type="button"
            className="absolute inset-0 bg-background/80 backdrop-blur-sm"
            onClick={() => !revokeBusy && setRevoke(null)}
            aria-label="Cancel revocation"
          />
          <Card
            role="dialog"
            aria-modal="true"
            aria-labelledby="revoke-title"
            className="relative z-10 mx-4 w-full max-w-md"
          >
            <CardContent className="space-y-4 p-6">
              <div className="flex items-start gap-3">
                <AlertTriangle className="h-5 w-5 shrink-0 text-destructive" aria-hidden="true" />
                <div>
                  <h2 id="revoke-title" className="font-semibold">
                    {revoke.key.revoked ? "Revoke successors" : "Revoke client key"}
                  </h2>
                  <p className="mt-1 text-sm text-muted-foreground">
                    {revoke.key.revoked
                      ? "This key is already revoked. Its active successors are revoked now."
                      : `Requests signed by ${revoke.key.client_id || "this key"} are refused within 30 seconds. A revoked key can never be registered again.`}
                  </p>
                  <p className="mt-2 break-all font-mono text-xs">{revoke.key.kid}</p>
                </div>
              </div>
              {(revoke.key.descendants?.length ?? 0) > 0 && (
                <div className="rounded-md border border-destructive/30 bg-destructive/5 p-3 text-sm">
                  <p className="font-medium">
                    {revoke.key.descendants?.length} active successor
                    {revoke.key.descendants?.length === 1 ? "" : "s"} will also be revoked:
                  </p>
                  <ul className="mt-1 space-y-0.5" data-testid="revoke-descendants">
                    {revoke.key.descendants?.map((kid) => (
                      <li key={kid} className="break-all font-mono text-xs">
                        {kid}
                        {byKid.get(kid)?.client_id ? ` (${byKid.get(kid)?.client_id})` : ""}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
              {revokeError && (
                <p role="alert" className="text-sm text-destructive">
                  {revokeError}
                </p>
              )}
              <div className="flex justify-end gap-2">
                <Button variant="outline" onClick={() => setRevoke(null)} disabled={revokeBusy}>
                  Cancel
                </Button>
                <Button variant="destructive" onClick={confirmRevoke} disabled={revokeBusy}>
                  {revokeBusy ? (
                    <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                  ) : revoke.key.revoked ? (
                    "Revoke successors"
                  ) : (
                    "Revoke key"
                  )}
                </Button>
              </div>
            </CardContent>
          </Card>
        </div>
      )}
    </div>
  );
}

function KeyList({
  keys,
  isLoading,
  byKid,
  onRevoke,
}: {
  keys: ClientKey[];
  isLoading: boolean;
  byKid: Map<string, ClientKey>;
  onRevoke: (key: ClientKey, cascade: boolean) => void;
}) {
  if (isLoading) {
    return (
      <Card>
        <CardContent className="space-y-3 p-4" data-testid="client-keys-loading">
          {[1, 2].map((i) => (
            <div key={i} className="h-4 animate-pulse rounded bg-muted" />
          ))}
        </CardContent>
      </Card>
    );
  }
  if (keys.length === 0) {
    return (
      <Card>
        <CardContent className="flex flex-col items-center p-8 text-center">
          <KeyRound className="mb-3 h-10 w-10 text-muted-foreground" aria-hidden="true" />
          <p className="font-medium">No client keys registered</p>
          <p className="mt-1 text-sm text-muted-foreground">
            Register a service&apos;s public key below, or add a JWKS URL to register keys from it.
          </p>
        </CardContent>
      </Card>
    );
  }
  return (
    <Card>
      <CardContent className="overflow-x-auto p-0">
        <table className="w-full text-sm">
          <thead>
            <tr className="border-b border-border text-left text-xs uppercase tracking-wider text-muted-foreground">
              <th className="px-4 py-3 font-medium">Client</th>
              <th className="px-4 py-3 font-medium">Key id</th>
              <th className="px-4 py-3 font-medium">Scopes</th>
              <th className="px-4 py-3 font-medium">Added by</th>
              <th className="px-4 py-3 font-medium">State</th>
              <th className="px-4 py-3 text-right font-medium">Action</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-border">
            {keys.map((key) => {
              const state = keyState(key);
              const parent = key.registered_by_kid ? byKid.get(key.registered_by_kid) : undefined;
              const successors = key.descendants?.length ?? 0;
              return (
                <tr key={key.kid} data-testid={`client-key-row-${key.kid}`}>
                  <td className="px-4 py-3 font-medium">{key.client_id || "—"}</td>
                  <td className="px-4 py-3">
                    <span className="break-all font-mono text-xs" title={key.kid}>
                      {key.kid}
                    </span>
                    {key.registered_by_kid && (
                      <p className="mt-1 text-xs text-muted-foreground">
                        Rotated from{" "}
                        <span className="font-mono" title={key.registered_by_kid}>
                          {shortKid(key.registered_by_kid)}
                        </span>
                        {parent ? "" : " (not listed)"}
                      </p>
                    )}
                  </td>
                  <td className="px-4 py-3">
                    <div className="flex flex-wrap gap-1">
                      {(key.scopes ?? []).map((scope) => (
                        <Badge key={scope} variant="secondary" className="font-mono text-xs">
                          {scope}
                        </Badge>
                      ))}
                    </div>
                  </td>
                  <td className="px-4 py-3">
                    <Badge variant="outline">{sourceLabel(key.source)}</Badge>
                    <p className="mt-1 text-xs text-muted-foreground">
                      {formatDate(key.created_at)}
                    </p>
                  </td>
                  <td className="px-4 py-3">
                    <Badge
                      variant={
                        state === "active"
                          ? "default"
                          : state === "invalid"
                            ? "destructive"
                            : "secondary"
                      }
                      data-testid={`client-key-state-${key.kid}`}
                    >
                      {state}
                    </Badge>
                    {key.revoked && (
                      <p className="mt-1 text-xs text-muted-foreground">
                        {formatDate(key.revoked_at)}
                      </p>
                    )}
                  </td>
                  <td className="px-4 py-3 text-right">
                    {!key.revoked ? (
                      <Button size="sm" variant="outline" onClick={() => onRevoke(key, true)}>
                        <Trash2 className="mr-1.5 h-3.5 w-3.5" aria-hidden="true" />
                        Revoke
                      </Button>
                    ) : successors > 0 ? (
                      <Button size="sm" variant="outline" onClick={() => onRevoke(key, true)}>
                        Revoke successors ({successors})
                      </Button>
                    ) : null}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </CardContent>
    </Card>
  );
}

const DEFAULT_SCOPES = ["events:read"];

function RegisterForm({
  proposal,
  onRegistered,
}: {
  proposal?: KeyProposal;
  onRegistered: () => unknown;
}) {
  const [proposed, setProposed] = useState(!!proposal);
  const [clientId, setClientId] = useState(proposal?.client_id ?? "");
  const [jwkText, setJwkText] = useState(proposal ? JSON.stringify(proposal.jwk) : "");
  const [scopes, setScopes] = useState<string[]>(proposal?.scopes ?? DEFAULT_SCOPES);
  const [busy, setBusy] = useState(false);
  const [formError, setFormError] = useState("");
  const [result, setResult] = useState<RegisterResult | null>(null);

  const submit = async () => {
    setFormError("");
    setResult(null);
    let jwk: ReturnType<typeof parsePublicJwk>;
    try {
      jwk = parsePublicJwk(jwkText.trim());
    } catch (err) {
      setFormError(err instanceof Error ? err.message : "The JWK is not valid.");
      return;
    }
    setBusy(true);
    try {
      setResult(
        await registerClientKey({
          client_id: clientId.trim(),
          jwk,
          scopes: CLIENT_KEY_SCOPES.filter((scope) => scopes.includes(scope)),
        })
      );
      setClientId("");
      setJwkText("");
      setScopes(DEFAULT_SCOPES);
      setProposed(false);
      await onRegistered();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : "The key was not registered. Try again.");
    }
    setBusy(false);
  };

  const ready = !busy && clientId.trim() !== "" && jwkText.trim() !== "" && scopes.length > 0;

  return (
    <Card>
      <CardContent className="space-y-4 p-5">
        <div className="flex items-center gap-2">
          <Plus className="h-4 w-4 text-muted-foreground" aria-hidden="true" />
          <h2 className="font-semibold">Register a client key</h2>
        </div>
        {proposed && (
          <ProposedBanner
            action="Register key"
            onDiscard={() => {
              setProposed(false);
              setClientId("");
              setJwkText("");
              setScopes(DEFAULT_SCOPES);
            }}
          />
        )}
        <KeypairGuide />
        <div className="space-y-1.5">
          <Label htmlFor="client-key-client-id">Client id</Label>
          <Input
            id="client-key-client-id"
            value={clientId}
            onChange={(e) => setClientId(e.target.value)}
            placeholder="billing-worker"
            autoComplete="off"
          />
          <p className="text-xs text-muted-foreground">The iss claim your service signs with.</p>
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="client-key-jwk">Public JWK (P-256)</Label>
          <Textarea
            id="client-key-jwk"
            value={jwkText}
            onChange={(e) => setJwkText(e.target.value)}
            placeholder='{"kty":"EC","crv":"P-256","x":"…","y":"…"}'
            className="font-mono text-xs"
            spellCheck={false}
          />
          <p className="text-xs text-muted-foreground">
            Paste the public key only. A JWK carrying private key material (
            <span className="font-mono">d</span>, <span className="font-mono">p</span>,{" "}
            <span className="font-mono">q</span>, <span className="font-mono">k</span>…) is refused
            before it leaves your browser.
          </p>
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
        {formError && (
          <p role="alert" className="text-sm text-destructive">
            {formError}
          </p>
        )}
        {result && (
          <div
            role="status"
            className="rounded-md border border-green-500/30 bg-green-500/5 p-3 text-sm"
          >
            {result.already_registered ? "This key was already registered" : "Registered"} for{" "}
            <strong>{result.client_id}</strong>. Your service signs with key id{" "}
            <span className="break-all font-mono" data-testid="registered-kid">
              {result.kid}
            </span>
          </div>
        )}
        <Button onClick={submit} disabled={!ready}>
          {busy ? <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" /> : "Register key"}
        </Button>
      </CardContent>
    </Card>
  );
}
