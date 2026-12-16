import { Container, getContainer } from "@cloudflare/containers";

interface Env {
  CORE: DurableObjectNamespace<AllSourceCore>;
  ALLSOURCE_KEY: string;
}

const TENANT = "notes";

// One AllSource Core container per tenant, reached through its Durable Object.
// Container disk is ephemeral: when the container stops, its WAL and Parquet
// files go with it.
export class AllSourceCore extends Container<Env> {
  defaultPort = 3900;
  sleepAfter = "10m";
  constructor(ctx: DurableObjectState<Env>, env: Env) {
    super(ctx, env);
    this.envVars = {
      ALLSOURCE_BOOTSTRAP_API_KEY: env.ALLSOURCE_KEY,
      ALLSOURCE_BOOTSTRAP_TENANT_ID: TENANT,
    };
  }
}

// The Worker plays the hosted gateway's part: it checks the key and sets the
// tenant on every request, so the notes app sends no tenant id.
export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    const core = getContainer(env.CORE, TENANT);
    if (request.headers.get("authorization") !== `Bearer ${env.ALLSOURCE_KEY}`) {
      return new Response("unauthorized\n", { status: 401 });
    }
    if (url.pathname === "/__stop") {
      await core.destroy();
      return new Response("stopped\n");
    }
    if (request.method === "GET") url.searchParams.set("tenant_id", TENANT);
    let body: BodyInit | null = null;
    if (request.method !== "GET" && request.method !== "HEAD") {
      const text = await request.text();
      try {
        const json = JSON.parse(text);
        body = JSON.stringify(Array.isArray(json) ? json : { ...json, tenant_id: TENANT });
      } catch {
        body = text;
      }
    }
    return core.fetch(new Request(url, { method: request.method, headers: request.headers, body }));
  },
};
