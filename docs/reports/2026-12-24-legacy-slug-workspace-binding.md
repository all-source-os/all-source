# Legacy email-slug workspace binding (2026-12-24)

## Finding

Between 2026-04-13 (`587ed3b7a`) and 2026-09-27 (`58b7f5d2b`), every Google,
GitHub and Core-password sign-up created a tenant named
`entities.TenantSlug(email)`, for example `jane-at-acme-co-uk`. That code stored
no owner: the tenant record holds only `id`, a display `name` and the trial
`subscription` and `quota` metadata. No Core user record, growth signup or
config entry links the tenant to an email or a provider subject.

Until this change, `oauthWorkspace` still bound any OAuth login with no
workspace registry entry to the tenant named by its email slug, with no team
record and no check of `EmailVerified`. Two identities reached a tenant they
might not own:

- **Collisions.** `TenantSlug` is not injective: `jane@acme.co.uk`,
  `jane@acme-co.uk`, `jane.doe@x` / `jane-doe@x` / `jane+doe@x` each map to one
  id. Any verified account at the other address signed in to the tenant.
- **Unverified Google email.** Google returns `verified_email`; the legacy
  branch ignored it (only invitation acceptance checked it).

The same legacy tenants also had no team record, so their owner was refused by
Client Keys (`403 owner_required`) and the Team page failed (`503`).

## Exposure

Active tenants whose id is a bare email slug (`*-at-*`, no `onboard-`, `ws-` or
`email-` prefix) created before 2026-09-27. The email-password path through the
auth service (`emailWorkspace`, tenant `email-<subject>`) and the Core-password
`LoginHandler` (tenant from the Core user record, `tenant-<username>`) never
bind by slug.

Operators list the affected tenants with
`GET /api/v1/admin/owner-invitations/candidates`: active tenants in the growth
backfill's legacy class (bare `-at-` id with subscription metadata), with no
`team:<tenant>:members` record and an event count above 0 (live Core stats,
falling back to the `quotas.events_used` mirror the admin list shows). The
admin list's `member_count` cannot answer this: it reads the metadata mirror and
does not distinguish a missing team record from an empty one.

## Fix

`legacyWorkspace` (`apps/control-plane/oauth_workspace.go`) admits a login to a
slug tenant only when the provider verified the email and the tenant's team
record already lists the exact subject (`oauth:<provider>:<id>`). That login
writes the subject's member-workspace pointer, so later logins select the
tenant by pointer and never read the slug again.

Every other case returns `errLegacyWorkspaceUnclaimed`. The OAuth callback
redirects to `/login?error=legacy_workspace_unclaimed`, which tells the user
their data is untouched and to email the support address for an owner
invitation. No team record and no replacement `ws-*` workspace is created:
a fresh empty workspace would hide the owner's data and leave a registry entry
that silently routes them away from it.

Recovery is the operator owner invitation (ADR-022 §4): issue it from the admin
tenant page for the owner's verified email, then send the owner
`https://all-source.xyz/login?invite_token=<token>`. The login page passes
`invite_token` to the provider sign-in; acceptance requires a verified email
equal to the invited one, makes the subject the team's admin and writes the
pointer.

Sessions the old binding already issued stay signed for 7 days, so the control
plane rechecks every OAuth session on an email-slug tenant against the team
record (`legacySessionGate`, `apps/control-plane/legacy_session_gate.go`) and
refuses a non-member with `401 legacy_workspace_unclaimed`; the dashboard then
shows the login page's recovery copy.

Since no durable record names the owner of a slug tenant, no tenant is healed
automatically. Each affected owner needs an invitation before or after deploy.

## Verification

Real Core (`newWorkspaceCore`):

- `TestLegacyWorkspaceBindingRealCore`: an unverified recorded member and a
  verified look-alike (`jane@acme-co.uk` against `jane@acme.co.uk`) are refused
  and get no registry entry; the verified recorded member enters and is pinned;
  after a Core restart a login with a changed email still lands by pointer.
- `TestLegacyWorkspaceOwnerInvitationRealCore`: a slug tenant with no team
  record refuses its owner and appears in the candidates list; the owner
  invitation admits the owner as admin, the tenant leaves the list, and the
  next login needs no invitation.
- `TestOAuthWorkspaceRealCore`: the unclaimed slug tenant creates neither a
  team record nor a replacement workspace.

## Residual

- Owners of affected tenants cannot sign in until they accept an invitation;
  the owner's own Studio tenant is one of them until its invitation is used.
- The admin owner-invitation panel shows the token, not the login link; the
  operator builds the link above.
- An unverified Google account cannot accept an invitation either; that owner
  needs a verified provider identity.
- The operator must confirm the owner's address out of band before inviting;
  the invitation's exact email match is the only check at acceptance.
