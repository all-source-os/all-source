import { ArrowDownRight, ArrowUpRight, Terminal } from "lucide-react";
import Link from "next/link";
import CheckoutHistory from "./checkout-history";
import styles from "./harness-home.module.css";

const primeGuide = "https://github.com/all-source-os/all-source/tree/main/apps/prime-mcp";

function Starter() {
  return (
    <section id="build-your-first-harness" className={styles.starter} aria-labelledby="setup-title">
      <div className={styles.sectionIntro}>
        <p className={styles.kicker}>
          <Terminal size={15} /> Self-service setup
        </p>
        <h2 id="setup-title">Build your first harness.</h2>
        <p>
          Run the checkout workflow on your laptop. It creates a disposable Git repo, runs two
          candidate releases and saves their evidence in Prime. Both environments are simulated.
        </p>
        <a href="/examples/checkout-release.mjs" download className={styles.primary}>
          Download the runnable example <ArrowUpRight size={16} />
        </a>
        <p>
          <a href={primeGuide} className={styles.textLink}>
            Prime installation guide ↗
          </a>
        </p>
      </div>
      <ol className={styles.steps}>
        <li>
          <h3>Run the release workflow</h3>
          <p>Start in the download directory with Git, Node 22+ and Rust installed.</p>
          <pre>
            <code>
              {"cargo install allsource-prime --version 0.31.0 --locked\nnode checkout-release.mjs"}
            </code>
          </pre>
          <p>
            The runner prints the project path and both releases. Open the <code>repo</code>{" "}
            directory inside that project to inspect the lockfile, review skill and Git history.
          </p>
        </li>
        <li>
          <h3>Connect a fresh coding agent</h3>
          <p>
            From that <code>repo</code> directory, register its sibling memory store with your
            client.
          </p>
          <pre>
            <code>
              {
                'codex mcp add checkout-example -- allsource-prime --mode mcp --data-dir "$PWD/../memory"'
              }
            </code>
          </pre>
          <details>
            <summary>Connect Claude Code instead</summary>
            <pre>
              <code>
                {
                  'claude mcp add --scope local checkout-example -- allsource-prime --mode mcp --data-dir "$PWD/../memory"'
                }
              </code>
            </pre>
          </details>
        </li>
        <li>
          <h3>Hand off the release</h3>
          <p>Open a new agent session in the same project and ask the following question.</p>
          <blockquote>
            Use checkout-example. Why did staging pass and production hold? Which fix shipped? Cite
            the Git commits, skill version and production checks.
          </blockquote>
          <details>
            <summary>Try the handoff before the fix ships</summary>
            <p>
              From the download directory, run <code>node checkout-release.mjs start</code>. It
              stops after the failed gate. Connect your agent to that project and inspect the hold.
              Resume with the supplied repair in a separate process:
            </p>
            <pre>
              <code>{'node checkout-release.mjs repair "<printed project path>"'}</code>
            </pre>
          </details>
          <details>
            <summary>Remove the example registration</summary>
            <pre>
              <code>codex mcp remove checkout-example</code>
            </pre>
            <pre>
              <code>claude mcp remove --scope local checkout-example</code>
            </pre>
          </details>
        </li>
        <li>
          <h3>Share the checkout skill with your team</h3>
          <p>
            The checkout skill tells an agent how to spot a duplicate charge and which evidence to
            cite.{" "}
            <a className={styles.textLink} href="/examples/replay-payment/SKILL.md" download>
              Download the checkout skill <ArrowDownRight size={14} />
            </a>
          </p>
          <p>
            If your team uses Wolf Pack, submit that skill for review. Once accepted, bundle it in a
            checkout plugin and generate your team’s marketplaces. Engineers can install the
            reviewed skill in Codex or Claude Code. Later runs keep their own skill version and
            evidence in Prime.
          </p>
        </li>
      </ol>
    </section>
  );
}

export default function HarnessHome() {
  return (
    <>
      <CheckoutHistory />
      <section className={styles.boundaries} aria-label="How the release harness fits together">
        <h2>Where AllSource fits</h2>
        <p>
          Your team writes the checkout skill once. Wolf Pack, a skill hub built on AllSource, lets
          a reviewer approve it and package it for teammates using Codex or Claude Code. Your runner
          decides which build ships. Prime links each release to the skill version and check results
          so the next agent can explain that decision.
        </p>
        <p>
          Postgres can store the same records. AllSource gives you the release history and agent
          queries, plus a skill hub that turns review decisions into installable plugins.
        </p>
        <details>
          <summary>Inspect the twelve-factor design</summary>
          <p>
            The sample runs on one laptop. These are the operating choices behind the example and
            the boundaries a team would handle in a deployed harness.
          </p>
          <dl>
            <dt>Codebase &amp; dependencies</dt>
            <dd>Each candidate pins the fixture adapter in Git beside the skill and workflow.</dd>
            <dt>Config &amp; backing services</dt>
            <dd>
              The replay reads its attempt count from the environment. The agent attaches to a
              project-specific Prime store over MCP.
            </dd>
            <dt>Build, release &amp; run</dt>
            <dd>
              A commit produces a hashed build. Both environment gates run that build. Passing both
              updates the sample’s serving version.
            </dd>
            <dt>Processes &amp; disposability</dt>
            <dd>
              Each candidate runs in a separate process. Workers exit before a new reader opens the
              saved history.
            </dd>
            <dt>Ports &amp; concurrency</dt>
            <dd>
              This local worker uses standard I/O. A hosted service would bind a port and coordinate
              concurrent promotions. The sample runs candidates in sequence.
            </dd>
            <dt>Environment parity</dt>
            <dd>
              Staging and production use identical skill code and build bytes. Only the replay input
              changes.
            </dd>
            <dt>Logs &amp; admin jobs</dt>
            <dd>
              The runner emits results to stdout. A one-off <code>inspect</code> command reads the
              saved release graph after the workers exit.
            </dd>
          </dl>
          <a className={styles.textLink} href="https://12factor.net/">
            The Twelve-Factor App ↗
          </a>
        </details>
      </section>
      <Starter />
      <section className={styles.workflows} aria-labelledby="workflows-title">
        <div className={styles.sectionIntro}>
          <p className={styles.kicker}>
            <ArrowDownRight size={16} /> More workflows
          </p>
          <h2 id="workflows-title">What else does your team keep looking up?</h2>
        </div>
        <div className={styles.workflowLinks}>
          <Link href="/solutions/agent-memory">
            <span>Engineering</span>
            <strong>Find the decision behind a service.</strong>
            <ArrowUpRight />
          </Link>
          <a href="/examples/support-approval.json">
            <span>Support</span>
            <strong>Trace a replacement approval to its case.</strong>
            <ArrowUpRight />
          </a>
          <div>
            <span>Go-to-market · example workflow</span>
            <strong>Trace an account decision to its owner and meeting notes.</strong>
          </div>
        </div>
      </section>
      <nav aria-label="Technical resources" className={styles.resources}>
        <Link href="/what-is-an-event-store">What is an event store?</Link>
        <Link href="/event-sourcing/patterns">Event sourcing patterns</Link>
        <Link href="/event-sourcing/patterns/projections-read-models">
          Projections and read models
        </Link>
        <Link href="/docs">Developer docs</Link>
        <Link href="/blog">Engineering notes</Link>
      </nav>
      <aside id="pricing" className={styles.help}>
        <div>
          <h2>Building something more specific?</h2>
          <p>
            Your team can start locally or explore hosted plans. Hands-on help is available for a
            custom build.
          </p>
        </div>
        <div className={styles.helpLinks}>
          <Link href="/pricing">
            See pricing <ArrowUpRight size={15} />
          </Link>
          <a href="mailto:sales@wolventech.com?subject=Custom%20engineering%20harness">
            Talk through a custom build <ArrowUpRight size={15} />
          </a>
        </div>
      </aside>
    </>
  );
}
