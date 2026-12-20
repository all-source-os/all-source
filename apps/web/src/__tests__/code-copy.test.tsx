import { fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CodeCopy } from "@/components/code-copy";
import { getPost } from "@/lib/blog";

afterEach(() => {
  document.body.innerHTML = "";
  vi.restoreAllMocks();
});

async function mountPost(slug: string) {
  const post = await getPost(slug);
  const article = document.createElement("article");
  article.innerHTML = post?.source ?? "";
  document.body.append(article);
  render(<CodeCopy />);
  return article;
}

describe("code copy", () => {
  it("copies a prompt block's text exactly, line breaks included", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    const article = await mountPost("four-ai-vendors-one-memory");

    const blocks = [...article.querySelectorAll("pre")];
    const prompt = blocks.find((pre) => pre.textContent?.includes("Save these three decisions"));
    expect(prompt).toBeDefined();
    const button = prompt?.parentElement?.querySelector("button");
    expect(button).toHaveTextContent("Copy");
    expect(article.querySelectorAll("button")).toHaveLength(blocks.length);

    fireEvent.click(button as HTMLButtonElement);
    await waitFor(() => expect(button).toHaveTextContent("Copied"));
    const copied = writeText.mock.calls[0]?.[0] as string;
    expect(copied.startsWith("I'm the CTO at Northwind Freight.")).toBe(true);
    expect(copied).toContain("\n1. The payments platform stays in AWS Frankfurt");
    expect(copied.endsWith("touches card data.")).toBe(true);
  });

  it("selects the block when the clipboard is unavailable", async () => {
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: vi.fn().mockRejectedValue(new Error("denied")) },
      configurable: true,
    });
    const article = await mountPost("four-ai-vendors-one-memory");
    const pre = article.querySelector("pre") as HTMLPreElement;
    const button = pre.parentElement?.querySelector("button") as HTMLButtonElement;

    fireEvent.click(button);
    await waitFor(() => expect(button).toHaveTextContent("Selected"));
    expect(window.getSelection()?.toString()).toContain(pre.textContent?.trim().slice(0, 20));
  });
});
