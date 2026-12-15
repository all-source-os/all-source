# SDK release

The TypeScript, Python and Go SDKs ship by tag. `tooling/sdk-release` checks
the version, pushes the release tags and waits until the registry serves the
new version. `.github/workflows/sdk-publish.yml` does the publishing. Neither
holds a registry credential: npm and PyPI accept the workflow through OIDC
trusted publishing, and the Go module proxy serves any public tag.

The Rust SDK is still published with `cargo publish` through the
`chronos-release` skill. `sdk-release status` reports it with the others.

| SDK | Package | Tag | Published by |
|---|---|---|---|
| TypeScript | `@allsourcedev/client` on npm | `sdk-typescript-v<X>` | `sdk-publish.yml` job `typescript` |
| Python | `allsource-client` on PyPI | `sdk-python-v<X>` | `sdk-publish.yml` job `python` |
| Go | `github.com/all-source-os/all-source/sdks/go` | `sdks/go/v<X>` and `sdk-go-v<X>` | the Go module proxy, warmed by job `go` |
| Rust | `allsource` on crates.io | `sdk-rust-v<X>` | `cargo publish` |

## One-time setup

Both registries need the owner to register the workflow as a trusted
publisher once. Until then the `typescript` and `python` jobs fail at the
publish step with a 403/`invalid-publisher` error, and nothing is uploaded.

**npm** (the package already exists):

1. Open npmjs.com → `@allsourcedev/client` → Settings → Trusted Publisher.
2. Choose GitHub Actions and enter:
   - Organization or user: `all-source-os`
   - Repository: `all-source`
   - Workflow filename: `sdk-publish.yml`
   - Environment: leave empty
3. Save.

**PyPI** (`allsource-client` does not exist yet, so this is a *pending*
publisher, which also reserves the name):

1. Open pypi.org → Your account → Publishing → "Add a new pending publisher".
2. Enter:
   - PyPI project name: `allsource-client`
   - Owner: `all-source-os`
   - Repository name: `all-source`
   - Workflow name: `sdk-publish.yml`
   - Environment name: `pypi`
3. Save. The first successful publish turns it into a normal trusted
   publisher.

**GitHub**: the `python` job runs in the `pypi` environment. GitHub creates
the environment on first use. Add protection rules to it only if a release
should wait for a manual approval.

## Release

From a clean `main` that has been pushed, with each SDK's version file at the
new version (`make set-sdk-version SDK=<sdk> VERSION=<X>`) and its CHANGELOG
entry committed:

```bash
cd tooling/sdk-release
cargo run --quiet -- status --version 0.31.1
cargo run --quiet -- release --version 0.31.1 typescript python go
```

`release` refuses when:
- HEAD is not `origin/main`;
- a version file at HEAD differs from `--version`;
- the registry already serves that version;
- a tag already exists locally or on `origin`.

It then creates annotated tags on HEAD, pushes them by name, confirms each
with `git ls-remote`, and polls the registries for up to 280 s.

Exit codes: `0` when every SDK is published, and `2` when one is still missing
at the deadline. The message names the SDKs still missing. Read the run:

```bash
gh run list -w sdk-publish.yml --limit 3
gh run view <id> --log-failed
```

Then resume the wait without re-tagging:

```bash
cargo run --quiet -- wait --version 0.31.1 typescript python go
```

## Failure modes

- **`typescript` job: `403 Forbidden ... Two-factor authentication or granular
  access token ... required`.** The npm trusted publisher is missing or does
  not name `sdk-publish.yml`. Redo the npm setup above, then re-run the job
  (`gh run rerun <id> --failed`); the tag stays as it is.
- **`python` job: `invalid-publisher`.** The PyPI pending publisher's fields do
  not match this repo, workflow file or the `pypi` environment.
- **`go` job: `go get` fails with `unknown revision`.** The tag is not
  `sdks/go/v<X>`, or `sdks/go/go.mod` does not declare
  `module github.com/all-source-os/all-source/sdks/go`.
- **`go` job: `unknown revision sdks/go/v<X>` although the tag is on origin.**
  Someone asked the proxy for `v<X>` before the tag existed, and
  proxy.golang.org and sum.golang.org cache that "not found" for up to about
  30 minutes. `sdk-release` never asks about an untagged Go version. Confirm
  the tag itself works with `GOPROXY=direct GONOSUMDB=github.com/all-source-os
  go get github.com/all-source-os/all-source/sdks/go@v<X>`, then re-run the job
  once the cache expires.
- **A version file and the tag disagree.** Each job checks this first and fails
  before publishing. Delete the remote tag only if nothing was published, fix
  the version file, push, and release again.
