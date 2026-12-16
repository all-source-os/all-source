import { describe, expect, it } from "vitest";
import { markdownToHTML } from "@/lib/blog";
import { parseMarkdyMeta } from "@/lib/rehype-markdy";

const fence = [
  "Before.",
  "",
  '```markdy fallback=/assets/blog/x.svg alt="Two services"',
  "scene type=architecture",
  'service A "A"',
  'service B "B"',
  'beat go "Go":',
  '  A -> B "call"',
  "```",
  "",
  "```ts",
  "const x = 1;",
  "```",
].join("\n");

describe("markdy fences in blog posts", () => {
  it("become an animated diagram slot with the static SVG inside", async () => {
    const html = await markdownToHTML(fence);

    expect(html).toContain('<figure class="markdy-diagram not-prose my-8"');
    expect(html).toContain('data-markdy="scene type=architecture');
    expect(html).toContain("A -> B &#x22;call&#x22;");
    expect(html).toContain('<img src="/assets/blog/x.svg" alt="Two services"');
    expect(html).not.toContain("language-markdy");
  });

  it("leave other code fences to the highlighter", async () => {
    const html = await markdownToHTML(fence);
    expect(html).toContain('data-language="ts"');
  });

  it("read quoted and bare meta values", () => {
    expect(parseMarkdyMeta('fallback=/a.svg alt="A and B"')).toEqual({
      fallback: "/a.svg",
      alt: "A and B",
    });
    expect(parseMarkdyMeta(undefined)).toEqual({});
  });
});
