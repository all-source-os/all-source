import { ChangelogSignup } from "@/components/changelog-signup";
import Footer from "@/components/sections/footer";
import HarnessHome from "@/components/sections/harness-home";
import styles from "@/components/sections/harness-home.module.css";
import Header from "@/components/sections/header";
import Hero from "@/components/sections/hero";
import { constructMetadata } from "@/lib/utils";

export const metadata = constructMetadata({
  title: "All Source (AllSource): Event Store and Agent Memory",
  description:
    "All Source (AllSource) is an event store with agent memory. Trace a release from a Git commit to production, then hand the evidence to a fresh agent.",
  canonical: "/",
});

export default function Home() {
  return (
    <main className={`marketing-theme dark relative min-h-screen ${styles.page}`}>
      <Header homepage />
      <div className={styles.canvas}>
        <Hero />
        <HarnessHome />
      </div>
      <div className={styles.news}>
        <ChangelogSignup placement="home" />
      </div>
      <Footer />
    </main>
  );
}
