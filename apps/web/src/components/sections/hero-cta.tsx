"use client";

import { ArrowDown, ArrowUpRight } from "lucide-react";
import { useGrowthFlag } from "@/lib/growth-flags";
import styles from "./harness-home.module.css";

export default function HeroCta() {
  const variant = useGrowthFlag("homepage-hero-cta");

  return (
    <div className={styles.actions} data-experiment-variant={variant}>
      {variant === "docs-first" ? (
        <a className={styles.primary} href="/docs">
          Read the docs <ArrowUpRight size={18} />
        </a>
      ) : (
        <a className={styles.primary} href="#build-your-first-harness">
          Build your first harness <ArrowUpRight size={18} />
        </a>
      )}
      <a className={styles.textLink} href="#checkout-example">
        See the checkout example <ArrowDown size={16} />
      </a>
    </div>
  );
}
