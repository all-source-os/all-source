import type { Metadata } from "next";
import { constructMetadata } from "@/lib/utils";

export const metadata: Metadata = constructMetadata({
  title: "AllSource Use Cases: Audit, Replay, Agent Memory",
  description:
    "AllSource Event Store use cases: audit trails, event replay and debugging, AI-agent memory with provenance, and financial transaction history.",
  canonical: "/use-cases",
});

export default function UseCasesLayout({ children }: { children: React.ReactNode }) {
  return children;
}
