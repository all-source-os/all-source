import { GitPullRequest, Plus } from "lucide-react";
import runs from "../../../public/examples/checkout-release.json";
import styles from "./harness-home.module.css";

export default function CheckoutHistory() {
  return (
    <section id="checkout-example" className={styles.example} aria-labelledby="example-title">
      <div className={styles.sectionIntro}>
        <p className={styles.kicker}>
          <GitPullRequest size={15} /> Checkout / delivery handoff
        </p>
        <h2 id="example-title">Staging passed. Why did production stop?</h2>
        <p>
          One order, one charge. Staging sent the request once. The production check replayed it
          after a lost receipt. The update charged twice. The harness held the release.
        </p>
        <p>
          A fresh Codex session followed the saved gate records to the fix. Open either attempt to
          see the Git commit and the evidence it retrieved.
        </p>
        <a className={styles.textLink} href="/examples/checkout-agent-answer.txt">
          Read the fresh agent’s answer ↗
        </a>
      </div>
      <div className={styles.receipt}>
        <div className={styles.receiptHead}>
          <strong>Release evidence</strong>
          <span>Local fixture</span>
        </div>
        {runs.map((run) => (
          <details className={styles.event} key={run.commit}>
            <summary>
              <span>{run.commit.slice(0, 7)}</span>
              <strong>
                {run.name} · {run.outcome}
              </strong>
              <Plus size={16} />
            </summary>
            <dl>
              <dt>Git commit</dt>
              <dd>{run.commit}</dd>
              <dt>Build SHA-256</dt>
              <dd>{run.digest}</dd>
              <dt>Workflow</dt>
              <dd>{run.workflow}</dd>
              <dt>Skill</dt>
              <dd>{run.skill}</dd>
              {run.checks.map((c) => (
                <div key={c.source} className={styles.recordGroup}>
                  <dt>{c.name} replay</dt>
                  <dd>
                    {c.attempts} {c.attempts === 1 ? "request" : "requests"} · {c.charges}{" "}
                    {c.charges === 1 ? "charge" : "charges"}
                  </dd>
                  <dt>Record</dt>
                  <dd>{c.source}</dd>
                </div>
              ))}
              <dt>Left serving</dt>
              <dd>{run.serving}</dd>
            </dl>
          </details>
        ))}
        <div className={styles.receiptFoot}>
          <span>Read back from AllSource Prime</span>
          <a href="/examples/checkout-release.json">View records ↗</a>
        </div>
      </div>
    </section>
  );
}
