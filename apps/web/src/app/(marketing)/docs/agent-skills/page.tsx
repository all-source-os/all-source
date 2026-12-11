import { constructMetadata } from "@/lib/utils";

export const metadata = constructMetadata({
  title: "Agent skills on AllSource — download",
  description:
    "Download the ritual planning skill and the howl skill-hub example, and see how each keeps its state in AllSource.",
  canonical: "/docs/agent-skills",
});

const GUIDE_URL =
  "https://github.com/all-source-os/all-source/tree/main/docs/use-cases/agent-skills";

const downloads = [
  {
    file: "ritual.zip",
    name: "ritual",
    what: "Idea to shipped change: Think, Spec, Plan, Build, Review, Ship, Reflect, anchored on one chronis epic.",
    install:
      "Unzip into ~/.claude/skills/ (Claude Code) or ~/.agents/skills/ (Codex). Needs cn (cargo install chronis).",
  },
  {
    file: "howl-router.zip",
    name: "howl-router",
    what: "The example hub's router: finds the hub skill that fits a request and installs its plugin.",
    install:
      "A plugin directory: add it to a local marketplace, or copy skills/howl/ into your skills folder.",
  },
  {
    file: "trail-pack.zip",
    name: "trail-pack (trail-notes)",
    what: "Meeting write-ups with decisions, owners and dates.",
    install: "As above, or copy skills/trail-notes/.",
  },
  {
    file: "den-pack.zip",
    name: "den-pack (den-lint)",
    what: "Workspace lints for Rust repositories, with the rules they follow.",
    install: "As above, or copy skills/den-lint/ and rules/.",
  },
];

export default function AgentSkillsPage() {
  return (
    <div className="mx-auto w-full max-w-screen-md px-4 lg:px-8 py-24">
      <h1 className="text-3xl font-bold text-foreground sm:text-4xl mb-2">
        Agent skills on AllSource
      </h1>
      <p className="text-lg text-muted-foreground mb-10">
        Three jobs Claude or Codex do every day, each keeping its state in an embedded AllSource
        store on the laptop: find a skill, plan and ship a feature, remember across sessions.
      </p>

      <div className="prose prose-neutral dark:prose-invert max-w-none space-y-8">
        <section>
          <h2 className="text-xl font-semibold text-foreground mb-3">What each one keeps</h2>
          <ul className="space-y-2 text-sm text-muted-foreground">
            <li>
              <strong className="text-foreground">Find a skill</strong>: a hub router built with{" "}
              <a
                href="https://github.com/wolven-tech/wolf-pack"
                className="text-foreground underline"
                target="_blank"
                rel="noopener noreferrer"
              >
                wolf-pack
              </a>{" "}
              keeps its catalogue as <code>hub.*</code> events under <code>.wolf-pack/</code> and
              ranks entries by meaning through Prime.
            </li>
            <li>
              <strong className="text-foreground">Plan and ship</strong>: <code>ritual</code>{" "}
              anchors the flow on a chronis epic; every claim and done is an event in{" "}
              <code>.chronis/</code>.
            </li>
            <li>
              <strong className="text-foreground">Remember</strong>:{" "}
              <a href="/docs/prime/quickstart" className="text-foreground underline">
                Prime
              </a>{" "}
              keeps decisions the agent saved, searchable by meaning, in{" "}
              <code>~/.prime/memory</code>.
            </li>
          </ul>
          <p className="text-sm text-muted-foreground mt-3">
            With sync on, the same events reach your tenant. The full guide, with diagrams and the
            storage options:{" "}
            <a
              href={GUIDE_URL}
              className="text-foreground underline"
              target="_blank"
              rel="noopener noreferrer"
            >
              docs/use-cases/agent-skills
            </a>
            .
          </p>
        </section>

        <section>
          <h2 className="text-xl font-semibold text-foreground mb-3">Downloads</h2>
          <div className="space-y-4">
            {downloads.map((d) => (
              <div key={d.file} className="rounded-xl border border-border p-5">
                <h3 className="font-semibold text-foreground mb-1">
                  <a href={`/skills/${d.file}`} download className="underline">
                    {d.file}
                  </a>{" "}
                  <span className="text-sm font-normal text-muted-foreground">{d.name}</span>
                </h3>
                <p className="text-sm text-muted-foreground">{d.what}</p>
                <p className="text-xs text-muted-foreground mt-2">{d.install}</p>
              </div>
            ))}
          </div>
          <p className="text-sm text-muted-foreground mt-3">
            The howl plugins are a fictional example hub. Routing uses <code>pack route</code>.
            Where <code>pack</code> or its Prime cannot be reached, the router chooses from its own
            plugin table and says the router was not used.
          </p>
        </section>
      </div>
    </div>
  );
}
