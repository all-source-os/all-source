import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { BlogHero } from "@/components/blog-hero-video";
import { getPost } from "@/lib/blog";

describe("blog hero", () => {
  it("plays a post's film in place, with the image as poster", () => {
    const { container } = render(
      <BlogHero title="Film post" image="/assets/blog/poster.webp" video="/assets/blog/film.mp4" />
    );
    const video = container.querySelector("video");
    expect(video).not.toBeNull();
    expect(video).toHaveAttribute("src", "/assets/blog/film.mp4");
    expect(video).toHaveAttribute("poster", "/assets/blog/poster.webp");
    expect(video).toHaveAttribute("controls");
    expect(container.querySelector("a")).toBeNull();
  });

  it("prefers videoPoster over the og image", () => {
    const { container } = render(
      <BlogHero
        title="Film post"
        image="/assets/blog/og.webp"
        video="/assets/blog/film.mp4"
        videoPoster="/assets/blog/frame.webp"
      />
    );
    expect(container.querySelector("video")).toHaveAttribute("poster", "/assets/blog/frame.webp");
  });

  it("renders a plain post's image and no video", () => {
    const { container } = render(<BlogHero title="Plain post" image="/assets/blog/cover.webp" />);
    expect(container.querySelector("video")).toBeNull();
    expect(container.querySelector("img[data-zoom-image]")).not.toBeNull();
  });

  it("reads video from frontmatter for the films", async () => {
    const rerun = await getPost("four-ai-vendors-one-memory");
    expect(rerun?.metadata.video).toBe("/assets/blog/four-ai-vendors-one-memory.mp4");
    expect(rerun?.metadata.image).toBe("/assets/blog/four-ai-vendors-one-memory-poster.webp");
    expect(rerun?.source).not.toMatch(/Suspicious|injection/i);
    expect(rerun?.source).not.toContain("portable-memory-second-run");

    const week = await getPost("one-memory-four-ai-vendors");
    expect(week?.metadata.video).toBe("/assets/blog/portable-memory-week.mp4");
    expect(week?.source).not.toContain("portable-memory-week.mp4");
  });
});
