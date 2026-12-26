"use client";

import { useSearchParams } from "next/navigation";
import { Suspense } from "react";
import { ClientKeysManager } from "@/components/client-keys/client-keys-manager";
import { FadeIn } from "@/components/ui/fade-in";
import { PROPOSAL_PARAM } from "@/lib/client-keys";

function ManagerWithProposal() {
  const proposal = useSearchParams().get(PROPOSAL_PARAM);
  return <ClientKeysManager proposal={proposal} />;
}

export default function ClientKeysPage() {
  return (
    <div className="space-y-6">
      <FadeIn delay={0.1} inView>
        <div>
          <h1 className="text-2xl font-bold tracking-tight md:text-3xl">Client keys</h1>
          <p className="mt-1 text-muted-foreground">
            Register the P-256 public keys your services sign requests with. A service holds the
            private key and signs a 60-second assertion per request; the Rust, TypeScript, Python
            and Go SDKs sign for you and can rotate a key without you.{" "}
            <a
              className="underline hover:text-foreground"
              href="https://github.com/all-source-os/all-source/blob/main/docs/guides/REGISTERED_CLIENT_KEYS.md"
              target="_blank"
              rel="noreferrer"
            >
              Registered client keys guide
            </a>
          </p>
        </div>
      </FadeIn>
      <FadeIn delay={0.2} inView>
        <Suspense fallback={null}>
          <ManagerWithProposal />
        </Suspense>
      </FadeIn>
    </div>
  );
}
