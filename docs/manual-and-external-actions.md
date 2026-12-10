# Manual and external actions

Chronis tracks executable agent work only. Records below preserve actions that
need account authority, irreversible publication, external credentials, elapsed
observation, or third-party response. Pending records do not prove completion.

## AS-EXT-001: Publish AllSource Prime to crates.io and MCP Registry

- Source bead: `t-e881ad`
- Owner: crate and `all-source-os` namespace publisher
- Trigger: `apps/prime-mcp/server.json`, crate metadata, tests, and package dry run are current and valid
- Action: publish `allsource-prime` release, authenticate namespace ownership, then publish registry entry
- Evidence to record: crates.io version URL, registry URL, release digest, publication date
- Agent follow-up after evidence exists: verify install plus registry discovery and create a repair bead only for a concrete defect
- Product/release impact: local package and registry metadata can be release-ready while official discovery remains pending
- Status: pending

## AS-EXT-002: Publish LangGraph AllSource checkpointer listing

- Source bead: `t-e8cb11`
- Owner: authorised ecosystem publisher
- Trigger: local and hosted restart round-trip evidence plus publication packet are current
- Action: submit or publish the checkpointer through the chosen LangGraph ecosystem channel
- Evidence to record: submission receipt, public listing URL, rejection, or explicit decision not to publish
- Agent follow-up after evidence exists: verify published install instructions and create a repair bead only for a concrete defect
- Product/release impact: integration can remain usable before ecosystem listing exists
- Status: pending

## AS-EXT-003: Reconcile qualifying customer and revenue outcomes

- Source bead: `t-c594ba`
- Owner: future evidence review
- Trigger: qualifying non-founder usage, payment, renewal, refund, or cancellation occurs
- Action: reconcile trusted billing and activation records over an explicit window
- Evidence to record: source identifiers, window dates, qualification rules, payment versus renewal state, counterevidence, and customer work removed
- Agent follow-up after evidence exists: update evidence ledger and create a bead only for a concrete product or instrumentation defect
- Product/release impact: shipped restart/provenance proof remains internal evidence; customer value and renewal remain unproven
- Status: pending

## AS-EXT-004: Operate design-partner acquisition

- Source bead: `t-886c72` and its external-operation children
- Owner: authorised outreach and production-account operator
- Trigger: applicant flow, retention controls, message packet, and production configuration instructions are ready
- Action: configure production anti-abuse credentials, send approved outreach, and operate applicant follow-up
- Evidence to record: configuration receipt without secrets, sent-message IDs, applications, qualified integrations, retention deletions, and weekly-active partner windows
- Agent follow-up after evidence exists: create repair tasks for concrete flow or instrumentation defects
- Product/release impact: acquisition remains unproven until external operation produces evidence
- Status: pending

## AS-EXT-005: Verify Sunday Club listing

- Source task: `t-d4ac6d`
- Owner: authorised Sunday Club account operator
- Trigger: submission exists in founder account
- Action: confirm receipt and public listing state in authenticated account
- Evidence to record: submission ID, status, public URL or rejection, and date
- Agent follow-up after evidence exists: update launch evidence; create repair task only for rejected metadata or broken public route
- Product/release impact: prior submission claim remains unverified without receipt or listing evidence
- Status: pending

## AS-EXT-006: Sign, device-test, and publish AllSource mobile apps

- Source tasks: `t-73fba7`, `t-4e28fb`
- Owner: authorised Apple Developer and Google Play account operator
- Trigger: Android and iOS product journeys, entitlement lifecycle, website pages, internal QA packet, copy, privacy declarations, and support routes are release-ready
- Action: create signed release-equivalent binaries, run physical-device accessibility and lifecycle checks, complete provider declarations and legal attestations, then submit releases
- Evidence to record: commit, version, artifact hashes, device and OS, install track or TestFlight build, screenshots, submission IDs, review state, approved versions, regions, and public URLs
- Agent follow-up after evidence exists: create a bead only for a concrete product, listing, signing, privacy, accessibility, or review defect
- Product/release impact: repository work can become release-ready, but signed-device proof and store availability remain unverified
- Status: pending

## AS-EXT-007: Submit event-sourcing comparison to qualified external channels

- Source bead: `t-ec3ae2`
- Owner: authorised channel operator
- Trigger: distribution packet identifies suitable destinations, destination rules, claim boundaries, canonical URL, CTA, disclosure, and privacy-safe attribution
- Action: send or submit only through routes whose current rules permit the contribution
- Evidence to record: dated receipt, live URL, rejection, or explicit decision not to submit
- Agent follow-up after evidence exists: update discovery evidence and create a repair bead only for a concrete product or instrumentation defect
- Product/release impact: comparison asset remains public and measurable; external referral evidence remains absent until distribution occurs
- Status: pending

## AS-EXT-008: Confirm ZSTD archive writes after Core deploy

- Source bead: epic `t-37f407` (Parquet ZSTD archive codec)
- Owner: Core deployer
- Trigger: a ZSTD archive codec change is merged and `allsource-core` is deployed with it; ZSTD is Deferred in [the decoded-limits design](plans/2026-12-05-parquet-zstd-design.md) (r10), so this waits for the later design that ships it
- Action: after the first flush on the deployed Core, read that file's footer (`allsource-inspect` over the volume) and confirm every column chunk reports `ZSTD(3)`
- Evidence to record: deploy date, the file path, the footer codec output
- Agent follow-up after evidence exists: none, unless a column chunk reports another codec; then a repair bead naming the writer
- Product/release impact: the ZSTD writer stays unproven in production until the deployed check is recorded
- Status: pending
