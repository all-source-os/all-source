# Signing KMS

Operating approval-gated signing ([ADR-026](../adr/026-approval-gated-signing.md)):
the master key, the signing-admin key, key import, grants, and the restore
drill. How tenants use signing is in the
[guide](../guides/APPROVAL_GATED_SIGNING.md).

Signing keys, grants and requests live in the system store of the tenant's
home Core (the leader). They are not replicated to followers. Losing the
leader's system store or the master key loses every signing key on that Core.

## Secrets and where they live

| Value | Held by | Form |
|---|---|---|
| `ALLSOURCE_KMS_MASTER_KEY` | each Core that is home to a signing tenant (Fly secret); one offline copy in the owner's password manager | base64 of 32 bytes |
| `ALLSOURCE_SIGNING_CALLER_KEY` | `allsource-control-plane` only (Fly secret) | base64 32-byte Ed25519 seed |
| `ALLSOURCE_SIGNING_CALLER_PUBKEY` | Core | base64 32-byte public key of the caller key |
| `ALLSOURCE_SIGNING_ADMIN_PUBKEYS` | Core and the control plane | `<kid>=<base64 public key>`, comma-separated |
| signing-admin private key | the owner's workstation, file mode 0600 | written by `signing-admin keygen` |

A malformed value counts as missing. Without the public keys every signing
route answers `503 signing_unconfigured`; without the master key or the system
store, `503 kms_unavailable`. Core logs which one, once, at boot.

## 1. Provision the master key

```bash
head -c 32 /dev/urandom | base64          # store this in the password manager first
fly secrets set ALLSOURCE_KMS_MASTER_KEY=<value> --app allsource-core
```

Store the offline copy before setting the secret. Master-key rotation is not
supported; it needs its own decision and a rewrap event.

## 2. The caller key pair

```bash
(umask 077; head -c 32 /dev/urandom | base64 > caller.seed)
fly secrets set ALLSOURCE_SIGNING_CALLER_KEY="$(cat caller.seed)" --app allsource-control-plane
fly secrets set ALLSOURCE_SIGNING_CALLER_PUBKEY="$(signing-admin pubkey --key caller.seed)" --app allsource-core
rm caller.seed
```

The caller key exists only on the control plane; Core holds its public half.

## 3. The signing-admin key

On the owner's workstation:

```bash
cargo run --manifest-path tooling/signing-admin/Cargo.toml -- \
  keygen --out ~/.allsource/signing-admin.key --kid owner-1
# prints: owner-1=<base64 public key>
```

Set that line as `ALLSOURCE_SIGNING_ADMIN_PUBKEYS` on Core and on the control
plane. The private key never leaves the workstation. Losing it means no key
or grant changes until a new admin public key is deployed.

Below, `signing-admin` is `cargo run --manifest-path
tooling/signing-admin/Cargo.toml --`. Every admin call uses these settings (flags or environment):

```bash
export SIGNING_ADMIN_URL=https://api.all-source.xyz
export SIGNING_ADMIN_TENANT=<tenant id>
export SIGNING_ADMIN_KEY=~/.allsource/signing-admin.key
export SIGNING_ADMIN_KID=owner-1
export SIGNING_ADMIN_SUB=<your name>
```

Each call mints a token for exactly that method, path and body, valid 120
seconds, with a fresh `jti` that Core accepts once.

## 4. Import or create a signing key

Import an existing seed so signatures match what clients already pin. The
seed is read from a file or stdin, never from the command line, and is never
printed:

```bash
signing-admin keys import --alias longhand-skills \
  --purpose longhand.skill.publish --seed-file - < seed.b64
signing-admin keys create --alias fresh-key --purpose example.purpose
signing-admin keys list
signing-admin keys disable --alias longhand-skills
signing-admin keys enable --alias longhand-skills
```

Aliases are 1 to 64 of `[a-z0-9._-]`, unique per tenant forever; one seed may
back two aliases. Keys are never destroyed.

## 5. Grants

```bash
signing-admin grants add --client-id longhand-request --thumbprint <jwk thumbprint> --role request
signing-admin grants add --client-id longhand-approve --thumbprint <jwk thumbprint> --role approve
signing-admin grants list
signing-admin grants revoke --client-id longhand-request --thumbprint <jwk thumbprint> --role request
```

The thumbprint is the client key's `kid` from its registration
([registered client keys](../guides/REGISTERED_CLIENT_KEYS.md)). A non-2xx
answer prints its status and error code and exits non-zero.

## 6. Restore drill

Run before any consumer deletes its own copy of a seed, and after any change
to the volume snapshot setup. The system store is under
`$ALLSOURCE_DATA_DIR/__system` on the `allsource_data` volume, which the
volume snapshot covers.

1. Pick a recent snapshot of the home Core's `allsource_data` volume.
2. Create a volume from it and start a fresh Core machine on it with the
   offline master key, the caller public key and the admin public keys.
3. `GET /api/v1/signing/keys/<alias>` through a client key with a grant: the
   key is listed with the public key the consumer pins.
4. File and approve a request over a test payload with the drill's request
   and approve keys; verify the signature with the public key.
5. Destroy the drill machine and volume.
6. Record the run below.

| Date | Snapshot | Core version | Keys restored | Signature verified | By |
|---|---|---|---|---|---|
| | | | | | |

## 7. Retention

Signing domains are kept verbatim. `allsource_signing_tenant_resident_events`
on `/metrics` counts each tenant's resident signing events by tenant
fingerprint; 100,000 for one tenant calls for a retention decision.
