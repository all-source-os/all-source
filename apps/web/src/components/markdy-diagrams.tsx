"use client";

import { useEffect } from "react";

// Animates every diagram slot rehype-markdy left in the post: when a slot
// scrolls into view, the Markdy renderer replaces its static SVG with the
// animated diagram. The renderer loads only on pages that have a slot.
export function MarkdyDiagrams() {
  useEffect(() => {
    const slots = Array.from(
      document.querySelectorAll<HTMLElement>("figure.markdy-diagram[data-markdy]")
    );
    if (slots.length === 0) return;
    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    const diagrams: { destroy(): void }[] = [];
    let disposed = false;

    const hydrate = async (slot: HTMLElement) => {
      const code = slot.dataset.markdy;
      if (!code) return;
      try {
        const { createDiagram } = await import("@markdy/renderer-dom");
        if (disposed) return;
        const fallback = Array.from(slot.childNodes);
        slot.replaceChildren();
        try {
          const diagram = createDiagram({
            container: slot,
            code,
            autoplay: !reducedMotion,
            loop: true,
            controls: true,
            copyright: false,
            studioLink: false,
          });
          if (slot.style.height && !diagram.isFitActive()) diagram.toggleFitView();
          diagrams.push(diagram);
        } catch (error) {
          // Keep the static SVG when the renderer cannot draw this diagram.
          slot.replaceChildren(...fallback);
          console.warn("Markdy diagram kept as static SVG", error);
        }
      } catch (error) {
        console.warn("Markdy renderer did not load; static SVGs stay", error);
      }
    };

    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          observer.unobserve(entry.target);
          void hydrate(entry.target as HTMLElement);
        }
      },
      { rootMargin: "200px" }
    );
    for (const slot of slots) observer.observe(slot);

    return () => {
      disposed = true;
      observer.disconnect();
      for (const diagram of diagrams) diagram.destroy();
    };
  }, []);

  return null;
}
