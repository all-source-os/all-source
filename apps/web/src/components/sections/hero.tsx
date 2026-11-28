import { ArrowDown, ArrowUpRight } from "lucide-react";
import GraphPlate from "./graph-plate";
import styles from "./harness-home.module.css";

export default function Hero() {
  return (
    <section id="hero" className={styles.hero} aria-labelledby="harness-title">
      <div className={styles.heroCopy}>
        <p className={styles.kicker}>
          <span className={styles.trace} aria-hidden="true" />
          Self-service for engineering teams
        </p>
        <h1 id="harness-title">
          Give your AI a memory <em>your team owns.</em>
        </h1>
        <p className={styles.lead}>
          Record releases in AllSource and link services to the people and decisions behind them.
          Even in a fresh chat, your agent can tell you who owns checkout and why it queues requests.
        </p>
        <div className={styles.actions}>
          <a className={styles.primary} href="#build-your-first-harness">
            Build your first harness <ArrowUpRight size={18} />
          </a>
          <a className={styles.textLink} href="#checkout-example">
            See the checkout example <ArrowDown size={16} />
          </a>
        </div>
        <p className={styles.clientLine}>
          AllSource Prime keeps records in your project. Use <strong>Codex</strong> or <strong>Claude Code</strong>.
        </p>
      </div>
      <GraphPlate />
    </section>
  );
}
