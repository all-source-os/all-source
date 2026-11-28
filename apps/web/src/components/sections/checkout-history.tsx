import { CornerDownRight, History, Plus } from "lucide-react";
import events from "../../../public/examples/checkout-history.json";
import styles from "./harness-home.module.css";

export default function CheckoutHistory() {
  return (
    <section id="checkout-example" className={styles.example} aria-labelledby="example-title">
      <div className={styles.sectionIntro}>
        <p className={styles.kicker}><History size={15} /> Event History / Worked example</p>
        <h2 id="example-title">“What changed in checkout?”</h2>
        <p>Checkout shipped version 2.4, then rolled back to 2.3. Open either record to check the answer.</p>
      </div>
      <div className={styles.receipt}>
        <div className={styles.receiptHead}>
          <span><CornerDownRight size={16} /> Checkout history</span>
          <span>26 NOV 2026 · UTC</span>
        </div>
        {events.map((event) => (
          <details className={styles.event} key={event.event_id}>
            <summary>
              <time dateTime={event.source_recorded_at}>{event.source_recorded_at.slice(11, 19)}</time>
              <strong>{event.title}</strong>
              <Plus size={16} aria-hidden="true" />
            </summary>
            <dl>
              <dt>Workspace</dt><dd>{event.workspace}</dd>
              <dt>Recorded at</dt><dd>{event.source_recorded_at}</dd>
              <dt>Event ID</dt><dd>{event.event_id}</dd>
            </dl>
          </details>
        ))}
        <div className={styles.receiptFoot}><span>Sample workspace</span><span>2 source events</span></div>
      </div>
    </section>
  );
}
