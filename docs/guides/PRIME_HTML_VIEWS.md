# Prime HTML dataset views

Call `prime_render_view` on the Prime MCP connection to display a dataset in an MCP Apps client such as Codex. The server reads the node type in bulk, applies the supplied filters and generates a complete HTML document. The result has a short row and byte count for the model and an embedded `text/html` resource for the user. The app reads its static display resource once and uses the rendered result without fetching individual rows.

For hosted data, use `https://api.all-source.xyz/api/v1/prime/mcp` with a tenant credential that has read access. The hosted server takes the tenant from the authenticated connection. The local Prime MCP connection reads its local store. The separate Event History connector and its OAuth endpoint are outside this request path.

## Recruiter outreach example

Ask “Show all WolvenTech recruiter outreach about contracts or consulting, with the recruiter, most recent message, and next action.” If the tenant stores those interactions under `recruiter_interaction` with the following properties, the client can call:

```json
{
  "node_type": "recruiter_interaction",
  "title": "WolvenTech recruiter outreach",
  "where": [
    {"path": "/company", "op": "equals", "values": ["WolvenTech", "WolvenTec"]},
    {"path": "/intent", "op": "equals", "values": ["contract", "consulting"]}
  ],
  "columns": [
    {"path": "/recruiter", "label": "Recruiter"},
    {"path": "/last_message", "label": "Most recent message"},
    {"path": "/next_action", "label": "Next action"}
  ]
}
```

Adapt the example to the node type and property paths in the connected store. Filters match case-insensitively. The server requires all clauses to match and accepts any listed value within each clause. Each row includes the Prime node ID for `prime_history`. Results are sorted by node update time, newest first. The view queries Prime graph records. Recruiter interactions held in other source systems become available here once represented in the graph.

The tool returns every match if the rendered HTML fits within 2 MiB. For a larger view, it returns an error so the caller can narrow the filter or reduce the selected columns. Case study measurements should record dataset size, matched rows, HTML bytes, MCP calls and end-to-end latency. Compare with the same view assembled through paginated `prime_search` calls.

In a local MCP smoke test, one render call filtered 65 synthetic records to 64 matches and returned 8,212 bytes of HTML. Fetching the same candidate set with `prime_search` took two calls before filtering. Chromium rendered all 64 rows from the tool result using the MCP Apps message flow.

Cloudflare [Code Mode](https://blog.cloudflare.com/code-mode-mcp/) runs agent-generated code against a typed API inside a sandbox. Prime uses a declarative view request to get the same server-side composition benefit for this operation. The tool accepts node types, property paths, filters and labels.
