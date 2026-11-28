import { ChangelogSignup } from "@/components/changelog-signup";
import Footer from "@/components/sections/footer";
import HarnessHome from "@/components/sections/harness-home";
import styles from "@/components/sections/harness-home.module.css";
import Header from "@/components/sections/header";
import Hero from "@/components/sections/hero";
import { constructMetadata } from "@/lib/utils";

export const metadata = constructMetadata({
  title: "Give Your AI a Memory Your Team Owns | AllSource",
  description:
    "Build your own engineering harness with agent memory and an event store. Ask what changed in checkout and inspect the release and rollback behind the answer.",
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
