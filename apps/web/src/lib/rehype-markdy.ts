// Turns a ```markdy fence in a blog post into a diagram slot that
// MarkdyDiagrams (client) animates. The slot keeps a static SVG of the same
// diagram, named by the fence meta, for readers without JavaScript, feeds and
// crawlers. `height` (px) fixes the slot's height so a tall diagram fits the
// screen instead of growing with the column width:
//
//   ```markdy fallback=/assets/blog/x.svg alt="What the diagram shows" height=640
//   scene type=architecture
//   ...
//   ```
//
// Runs before rehype-pretty-code, which would otherwise highlight the fence.

type HastNode = {
  type: string;
  tagName?: string;
  value?: string;
  properties?: Record<string, unknown>;
  data?: { meta?: string | null };
  children?: HastNode[];
};

function text(node: HastNode): string {
  if (node.type === "text") return node.value ?? "";
  return (node.children ?? []).map(text).join("");
}

export function parseMarkdyMeta(meta: string | null | undefined): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [, key, quoted, bare] of (meta ?? "").matchAll(/(\w+)=(?:"([^"]*)"|(\S+))/g)) {
    if (key) out[key] = quoted ?? bare ?? "";
  }
  return out;
}

function isMarkdyFence(node: HastNode): HastNode | undefined {
  if (node.type !== "element" || node.tagName !== "pre") return undefined;
  const code = node.children?.find((c) => c.type === "element" && c.tagName === "code");
  const classes = code?.properties?.className;
  return Array.isArray(classes) && classes.includes("language-markdy") ? code : undefined;
}

export function rehypeMarkdy() {
  return (tree: HastNode) => {
    const walk = (node: HastNode) => {
      const children = node.children;
      if (!children) return;
      for (let i = 0; i < children.length; i++) {
        const child = children[i];
        if (!child) continue;
        const code = isMarkdyFence(child);
        if (!code) {
          walk(child);
          continue;
        }
        const meta = parseMarkdyMeta(code.data?.meta);
        const alt = meta.alt ?? "Animated diagram";
        children[i] = {
          type: "element",
          tagName: "figure",
          properties: {
            className: ["markdy-diagram", "not-prose", "my-8"],
            dataMarkdy: text(code).trimEnd(),
            ariaLabel: alt,
            ...(/^\d+$/.test(meta.height ?? "") ? { style: `height:${meta.height}px` } : {}),
          },
          children: meta.fallback
            ? [
                {
                  type: "element",
                  tagName: "img",
                  properties: { src: meta.fallback, alt, loading: "lazy", className: ["w-full"] },
                  children: [],
                },
              ]
            : [],
        };
      }
    };
    walk(tree);
  };
}
