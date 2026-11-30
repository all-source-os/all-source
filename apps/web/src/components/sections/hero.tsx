import { ArrowDown, ArrowUpRight } from "lucide-react";
import ReleaseConsole from "./release-console";
import styles from "./harness-home.module.css";

export default function Hero() {
  return (
    <section id="hero" className={styles.hero} aria-labelledby="harness-title">
      <div className={styles.heroCopy}>
        <p className={styles.kicker}>
          <span className={styles.trace} aria-hidden="true" />
          Self-service engineering harness
        </p>
        <h1 id="harness-title">
          From terminal to <em>work delivered.</em>
        </h1>
        <p className={styles.lead}>
          Build your own release harness. Keep the rules in Git and share approved skills
          across your team’s coding agents. When a release stalls, the next engineer can see
          which check failed and what finally shipped.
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
          Share skills with <strong>Wolf Pack</strong>. Keep release evidence in <strong>AllSource Prime</strong>.
        </p>
      </div>
      <ReleaseConsole />
    </section>
  );
}
