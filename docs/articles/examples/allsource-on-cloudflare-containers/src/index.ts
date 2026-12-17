import { DurableObject, WorkerEntrypoint } from "cloudflare:workers";

interface Env {
  CORE: DurableObjectNamespace<AllSourceCore>;
  AI: Ai;
  ALLSOURCE_KEY: string;
}

const TENANT = "notes";
const CORE_PORT = 3900;
const EMBED_MODEL = "@cf/baai/bge-small-en-v1.5";

// Core's remote embedder speaks the OpenAI embeddings API; this answers it
// from Workers AI, so payload text never leaves Cloudflare.
export class EmbedProxy extends WorkerEntrypoint<Env> {
  async fetch(request: Request): Promise<Response> {
    const { input } = (await request.json()) as { input: string | string[] };
    const text = Array.isArray(input) ? input : [input];
    const out = (await this.env.AI.run(EMBED_MODEL, { text })) as { data: number[][] };
    console.log("[embed]", text.length, "inputs ->", out.data.length, "x", out.data[0]?.length);
    return Response.json({
      data: out.data.map((embedding, index) => ({ embedding, index })),
    });
  }
}

// One AllSource Core container per tenant, reached through its Durable Object.
// Container disk is ephemeral: when the container stops, its WAL and Parquet
// files go with it.
export class AllSourceCore extends DurableObject<Env> {
  async start(): Promise<void> {
    const container = this.ctx.container!;
    if (container.running) return;
    await container.interceptOutboundHttp("embed.internal", this.ctx.exports.EmbedProxy);
    container.start({
      enableInternet: false,
      env: {
        ALLSOURCE_BOOTSTRAP_API_KEY: this.env.ALLSOURCE_KEY,
        ALLSOURCE_BOOTSTRAP_TENANT_ID: TENANT,
        ALLSOURCE_EMBED_ENDPOINT: "http://embed.internal/v1/embeddings",
        ALLSOURCE_EMBED_MODEL: EMBED_MODEL,
      },
    });
  }

  async stop(): Promise<void> {
    if (this.ctx.container?.running) await this.ctx.container.destroy();
  }

  async fetch(request: Request): Promise<Response> {
    await this.start();
    const port = this.ctx.container!.getTcpPort(CORE_PORT);
    for (let attempt = 0; ; attempt++) {
      try {
        return await port.fetch(request.url, request.clone());
      } catch (error) {
        if (attempt >= 60) throw error;
        await new Promise((r) => setTimeout(r, 500));
      }
    }
  }
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    const core = env.CORE.getByName(TENANT);
    if (request.headers.get("authorization") !== `Bearer ${env.ALLSOURCE_KEY}`) {
      return new Response("unauthorized\n", { status: 401 });
    }
    if (url.pathname === "/__stop") {
      await core.stop();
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

// Types ctx.exports, so the Durable Object can hand EmbedProxy to the container.
declare global {
  namespace Cloudflare {
    interface GlobalProps {
      mainModule: typeof import("./index");
    }
  }
}
