import styles from "./harness-home.module.css";
import HeroCta from "./hero-cta";
import ReleaseConsole from "./release-console";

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
          Build your own release harness. Keep the rules in Git and share approved skills across
          your team’s coding agents. When a release stalls, the next engineer can see which check
          failed and what finally shipped.
        </p>
        <HeroCta />
        <p className={styles.clientLine}>
          Share skills with <strong>Wolf Pack</strong>. Keep release evidence in{" "}
          <strong>AllSource Prime</strong>.
        </p>
      </div>
      <ReleaseConsole />
    </section>
  );
}
