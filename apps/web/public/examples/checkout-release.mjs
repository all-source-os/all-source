// Run with Node 22+, Git and allsource-prime 0.31.0 in PATH.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(import.meta.url);
const skillPath = ".agents/skills/replay-payment/SKILL.md";
const instructions = `---
name: replay-payment
description: Review a checkout dependency promotion against saved environment replay evidence.
---
Read the release nodes in AllSource. Follow each release's verified_by links. Compare
staging and production by build digest before reporting a promotion. One order must
produce one charge even when a receipt is lost and the client retries. If either
check is missing, report unknown. Cite the commit, gate record and serving version.
The example's release worker alone writes the local production pointer.
`;
const workflow = {
  name: "promote-checkout",
  version: 3,
  skill: "replay-payment",
  skillVersion: 2,
  stages: [
    { environment: "staging", attempts: 1 },
    { environment: "production", attempts: 2 },
  ],
};
const skill = `import { key } from "./adapter.mjs";
const attempts = Number(process.env.REPLAY_ATTEMPTS);
const ledger = new Set();
for (let attempt = 1; attempt <= attempts; attempt++) ledger.add(key("order-42", attempt));
console.log(JSON.stringify({ attempts, charges: ledger.size }));
`;
const adapter = {
  "2.4.0": "export const key = (order) => order;\n",
  "2.5.0": "export const key = (order, attempt) => order + '-' + attempt;\n",
  "2.5.1": "export const key = (order, _attempt) => order;\n",
};

function git(repo, ...args) {
  return execFileSync("git", ["-C", repo, ...args], { encoding: "utf8", timeout: 10000 }).trimEnd();
}

async function withPrime(root, fn) {
  const server = spawn(
    process.env.PRIME_BIN || "allsource-prime",
    ["--mode", "mcp", "--data-dir", join(root, "memory")],
    {
      cwd: root,
      env: { PATH: process.env.PATH, HOME: process.env.HOME, RUST_LOG: "error" },
      stdio: ["pipe", "pipe", "inherit"],
    }
  );
  const lines = createInterface({ input: server.stdout })[Symbol.asyncIterator]();
  const done = once(server, "close");
  let id = 0;
  const watchdog = setTimeout(() => server.kill("SIGKILL"), 30000);
  async function request(method, params) {
    server.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: ++id, method, params })}\n`);
    for (;;) {
      const { value, done } = await lines.next();
      if (done) throw Error(`Prime closed before replying to ${method}`);
      const message = JSON.parse(value);
      if (message.id !== id) continue;
      if (message.error) throw Error(message.error.message);
      return message.result;
    }
  }
  try {
    await request("initialize", {
      protocolVersion: "2024-11-05",
      capabilities: {},
      clientInfo: { name: "checkout-release-example", version: "1" },
    });
    server.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
    return await fn(async (name, args) => {
      const result = await request("tools/call", { name, arguments: args });
      if (result.isError) throw Error(result.content[0].text);
      return JSON.parse(result.content[0].text);
    });
  } finally {
    server.stdin.end();
    try {
      await done;
    } finally {
      clearTimeout(watchdog);
    }
  }
}

function commitAdapter(repo, version) {
  writeFileSync(join(repo, "adapter.mjs"), adapter[version]);
  writeFileSync(join(repo, "dependencies.lock"), `checkout-adapter@${version}\n`);
  git(
    repo,
    "add",
    "adapter.mjs",
    "dependencies.lock",
    "workflow.json",
    "replay-payment.mjs",
    skillPath
  );
  git(
    repo,
    "-c",
    "user.name=Checkout example",
    "-c",
    "user.email=example@localhost",
    "-c",
    "commit.gpgsign=false",
    "commit",
    "-qm",
    `Pin checkout-adapter ${version}`
  );
  return git(repo, "rev-parse", "HEAD");
}

async function runCandidate(root, version) {
  const repo = join(root, "repo");
  const commit = commitAdapter(repo, version);
  const build = join(root, commit);
  mkdirSync(build);
  const hash = createHash("sha256");
  mkdirSync(join(build, ".agents/skills/replay-payment"), { recursive: true });
  for (const name of [
    "adapter.mjs",
    "dependencies.lock",
    "workflow.json",
    "replay-payment.mjs",
    skillPath,
  ]) {
    const contents = execFileSync("git", ["-C", repo, "show", `${commit}:${name}`]);
    writeFileSync(join(build, name), contents);
    hash.update(`${name}\0`).update(contents);
  }
  const digest = hash.digest("hex");
  const plan = JSON.parse(readFileSync(join(build, "workflow.json"), "utf8"));
  const previous = readFileSync(join(root, "production.version"), "utf8");
  await withPrime(root, async (call) => {
    async function record(type, properties) {
      const result = await call("prime_add_node", {
        type,
        properties: { domain: "checkout", ...properties },
      });
      return result.entity_id;
    }
    const run = await record("release", {
      name: version,
      previous,
      commit,
      digest,
      workflow: `${plan.name}@${plan.version}`,
      skill: `${plan.skill}@${plan.skillVersion}`,
    });
    let passed = true;
    for (const stage of plan.stages) {
      const output = execFileSync(process.execPath, [join(build, `${plan.skill}.mjs`)], {
        env: { ...process.env, REPLAY_ATTEMPTS: String(stage.attempts) },
        encoding: "utf8",
        timeout: 5000,
      });
      const result = JSON.parse(output);
      const check = await record("gate", {
        name: stage.environment,
        ...result,
        digest,
        outcome: result.charges === 1 ? "passed" : "held",
      });
      await call("prime_add_edge", { source: run, target: check, relation: "verified_by" });
      if (result.charges !== 1) {
        passed = false;
        break;
      }
    }
    if (passed) writeFileSync(join(root, "production.version"), version);
    await call("prime_update_node", {
      node_id: run,
      properties: {
        outcome: passed ? "delivered" : "held",
        serving: readFileSync(join(root, "production.version"), "utf8"),
      },
    });
  });
}

async function readEvidence(root) {
  return withPrime(root, async (call) => {
    const { nodes } = await call("prime_search", { type: "release", fields: "full" });
    const runs = [];
    for (const node of nodes) {
      const { nodes: checks } = await call("prime_neighbors", {
        node_id: node.id,
        direction: "outgoing",
        relation: "verified_by",
        fields: "full",
      });
      const { events } = await call("prime_history", { entity_id: node.id });
      runs.push({
        ...node.properties,
        source: node.id,
        checks: checks
          .map((n) => ({ ...n.properties, source: n.id }))
          .sort((a, b) => b.name.localeCompare(a.name)),
        recordedAt: events.at(-1).timestamp,
      });
    }
    return runs.sort((a, b) => a.name.localeCompare(b.name));
  });
}

async function main() {
  const [command, path, version] = process.argv.slice(2);
  if (command === "candidate" && ["2.5.0", "2.5.1"].includes(version))
    return runCandidate(resolve(path), version);
  if (command === "repair") {
    const root = resolve(path);
    const runs = await readEvidence(root);
    if (!runs.some((run) => run.name === "2.5.0" && run.outcome === "held"))
      throw Error("Expected a saved, held checkout 2.5.0 run.");
    if (!runs.some((run) => run.name === "2.5.1" && run.outcome === "delivered"))
      await runCandidate(root, "2.5.1");
    console.log(JSON.stringify(await readEvidence(root), null, 2));
    return;
  }
  if (command === "inspect") {
    console.log(JSON.stringify(await readEvidence(resolve(path)), null, 2));
    return;
  }
  if (command && command !== "start")
    throw Error("Usage: checkout-release.mjs [start | inspect DIRECTORY | repair DIRECTORY]");
  const root = mkdtempSync(join(tmpdir(), "checkout-delivery-"));
  const repo = join(root, "repo");
  mkdirSync(repo);
  git(repo, "init", "-q");
  mkdirSync(join(repo, ".agents/skills/replay-payment"), { recursive: true });
  writeFileSync(join(repo, skillPath), instructions);
  writeFileSync(join(repo, "workflow.json"), JSON.stringify(workflow, null, 2));
  writeFileSync(join(repo, "replay-payment.mjs"), skill);
  commitAdapter(repo, "2.4.0");
  writeFileSync(join(root, "production.version"), "2.4.0");
  for (const candidate of command === "start" ? ["2.5.0"] : ["2.5.0", "2.5.1"]) {
    execFileSync(process.execPath, [script, "candidate", root, candidate], {
      stdio: "inherit",
      timeout: 45000,
    });
  }
  const runs = await readEvidence(root);
  const expected = [
    ["2.5.0", "held", "2.4.0", 1, 2],
    ["2.5.1", "delivered", "2.5.1", 1, 1],
  ];
  assert.deepEqual(
    runs.map((r) => [r.name, r.outcome, r.serving, ...r.checks.map((c) => c.charges)]),
    expected.slice(0, command === "start" ? 1 : 2)
  );
  assert.ok(runs.every((run) => run.checks.every((check) => check.digest === run.digest)));
  console.error("Local sample only. Saved project:", root);
  console.log(JSON.stringify(runs, null, 2));
}

await main();
