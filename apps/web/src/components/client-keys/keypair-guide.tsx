"use client";

const OPENSSL = `# 1. Private key: stays on the machine that signs. Keep it in your secret store.
openssl ecparam -name prime256v1 -genkey -noout \\
  | openssl pkcs8 -topk8 -nocrypt -out client-key.pem

# 2. Public JWK: the only thing you paste here.
b64url() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }
openssl ec -in client-key.pem -pubout -outform DER 2>/dev/null | tail -c 64 > pub.raw
X=$(head -c 32 pub.raw | b64url); Y=$(tail -c 32 pub.raw | b64url)
printf '{"kty":"EC","crv":"P-256","x":"%s","y":"%s"}\\n' "$X" "$Y"`;

const TYPESCRIPT = `import { readFileSync } from "node:fs";
import { SuccessorKey } from "@allsourcedev/client";

const key = await SuccessorKey.fromPkcs8Pem(readFileSync("client-key.pem", "utf8"));
console.log(JSON.stringify(key.publicJwk()), key.kid);`;

const PYTHON = `from allsource_client import SuccessorKey
import json

key = SuccessorKey.from_pkcs8_pem(open("client-key.pem", "rb").read())
print(json.dumps(key.public_jwk()), key.kid)`;

function Snippet({ title, code }: { title: string; code: string }) {
  return (
    <div className="space-y-1">
      <p className="text-xs font-medium">{title}</p>
      <pre className="overflow-x-auto whitespace-pre rounded-md bg-muted p-3 font-mono text-xs">
        {code}
      </pre>
    </div>
  );
}

/** How to make a keypair locally; the private half never comes near this page. */
export function KeypairGuide() {
  return (
    <details className="rounded-md border border-border p-3 text-sm" data-testid="keypair-guide">
      <summary className="cursor-pointer font-medium">How to generate a keypair</summary>
      <div className="mt-3 space-y-3">
        <p className="text-muted-foreground">
          Generate the key on the machine or secret store that will sign requests. The private key (
          <span className="font-mono">client-key.pem</span>) never leaves it: not to this page, not
          to an agent, not to AllSource. Paste only the public JWK below.
        </p>
        <Snippet title="With openssl" code={OPENSSL} />
        <p className="text-muted-foreground">
          Or, with the PEM from step 1, let an SDK print the public JWK and its key id:
        </p>
        <Snippet title="TypeScript (@allsourcedev/client)" code={TYPESCRIPT} />
        <Snippet title="Python (allsource-client[assertion])" code={PYTHON} />
        <p className="text-muted-foreground">
          Go has <span className="font-mono">allsource.NewSuccessorKey(pem)</span> with{" "}
          <span className="font-mono">PublicJWK()</span> and{" "}
          <span className="font-mono">Kid()</span>; Rust has{" "}
          <span className="font-mono">allsource::SuccessorKey::from_pkcs8_pem</span> with{" "}
          <span className="font-mono">public_jwk()</span> and{" "}
          <span className="font-mono">kid()</span>.
        </p>
      </div>
    </details>
  );
}
