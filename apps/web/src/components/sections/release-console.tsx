"use client";

import { Check, GitCommitHorizontal, Pause, Terminal } from "lucide-react";
import { useState } from "react";
import runs from "../../../public/examples/checkout-release.json";
import styles from "./release-console.module.css";

export default function ReleaseConsole() {
  const [index, choose] = useState(0);
  const run = runs[index]!;
  const held = run.outcome === "held";
  return (
    <section className={styles.console} aria-label="Checkout release console">
      <header>
        <span>
          <Terminal size={17} /> Checkout / release runs
        </span>
        <small>Local replay</small>
      </header>
      <fieldset className={styles.switcher} aria-label="Inspect a release attempt">
        {runs.map((r, i) => (
          <button key={r.commit} type="button" aria-pressed={i === index} onClick={() => choose(i)}>
            <GitCommitHorizontal size={17} /> {r.name}{" "}
            <small>{r.outcome === "held" ? "Update" : "Fix"}</small>
          </button>
        ))}
      </fieldset>
      <div aria-live="polite" aria-atomic="true" className={styles.body}>
        <div className={styles.title}>
          <small>checkout-adapter / {run.commit.slice(0, 7)}</small>
          <h2>{held ? "Promotion held" : "Fix delivered"}</h2>
        </div>
        <ol className={styles.stages}>
          <li>
            <Check size={16} />
            <div>
              <strong>Git build</strong>
              <span>
                {run.skill} · {run.workflow}
              </span>
            </div>
          </li>
          {run.checks.map((check) => (
            <li key={check.source} data-held={check.outcome === "held"}>
              {check.outcome === "held" ? <Pause size={16} /> : <Check size={16} />}
              <div>
                <strong>{check.name === "staging" ? "Staging" : "Production gate"}</strong>
                <span>
                  {check.attempts === 1 ? "First request" : "Same order retried"} · {check.charges}{" "}
                  {check.charges === 1 ? "charge" : "charges"}
                </span>
              </div>
            </li>
          ))}
        </ol>
        <footer>
          <span>Serving in sample</span>
          <strong>checkout-adapter {run.serving}</strong>
        </footer>
      </div>
    </section>
  );
}
