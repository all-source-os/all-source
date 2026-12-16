"use client";

import { useEffect, useRef, useState } from "react";

// Images that open full screen on click: the post's hero and every image in
// its body, except one that links somewhere else (a video poster, say).
// Markdy diagrams are left out; their renderer has its own zoom and fullscreen.
const ZOOMABLE = "article img, img[data-zoom-image]";

type Zoomed = { src: string; alt: string };

function zoomTarget(el: Element | null): Zoomed | undefined {
  if (!(el instanceof HTMLImageElement) || !el.matches(ZOOMABLE)) return undefined;
  if (el.closest("figure.markdy-diagram")) return undefined;
  const link = el.closest("a");
  if (link && link.getAttribute("href") !== el.getAttribute("src")) return undefined;
  return { src: el.currentSrc || el.src, alt: el.alt };
}

// Fit-to-screen first; a click on the zoomed image toggles 2x, Esc, Close or a
// click on the backdrop closes it.
export function DiagramZoom() {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const [zoomed, setZoomed] = useState<Zoomed | null>(null);
  const [magnified, setMagnified] = useState(false);

  useEffect(() => {
    // Body images come from server-rendered HTML React does not reconcile, so
    // they can be marked here; the hero carries the same attributes in JSX.
    for (const img of document.querySelectorAll<HTMLImageElement>("article img")) {
      const target = zoomTarget(img);
      if (!target) continue;
      img.style.cursor = "zoom-in";
      img.tabIndex = 0;
      img.setAttribute("role", "button");
      img.setAttribute("aria-label", `Zoom: ${target.alt}`);
    }

    const open = (event: Event, target: Zoomed) => {
      event.preventDefault();
      setMagnified(false);
      setZoomed(target);
      dialogRef.current?.showModal();
    };
    const onClick = (event: MouseEvent) => {
      const target = zoomTarget(event.target instanceof Element ? event.target : null);
      if (target) open(event, target);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      const target = zoomTarget(event.target instanceof Element ? event.target : null);
      if (target) open(event, target);
    };
    document.addEventListener("click", onClick);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("click", onClick);
      document.removeEventListener("keydown", onKey);
    };
  }, []);

  return (
    // biome-ignore lint/a11y/useKeyWithClickEvents: the click closes on the backdrop only; Esc closes a modal dialog natively.
    <dialog
      ref={dialogRef}
      aria-label={zoomed ? `Zoomed: ${zoomed.alt}` : "Zoomed image"}
      className="m-auto h-[92vh] w-[96vw] max-w-none rounded-lg border bg-background p-0 text-foreground backdrop:bg-black/70"
      onClose={() => setZoomed(null)}
      onClick={(event) => {
        if (event.target === dialogRef.current) dialogRef.current?.close();
      }}
    >
      <div className="flex h-full w-full flex-col">
        <div className="flex items-center justify-between gap-4 border-b px-4 py-2 text-sm">
          <span className="truncate text-muted-foreground">Click the image to zoom in or out</span>
          <button
            type="button"
            className="rounded px-3 py-1 font-medium hover:bg-muted"
            onClick={() => dialogRef.current?.close()}
          >
            Close
          </button>
        </div>
        {zoomed && (
          <div className="min-h-0 flex-1 overflow-auto">
            <button
              type="button"
              aria-label={magnified ? "Zoom out" : "Zoom in"}
              className={
                magnified ? "block w-[200%] cursor-zoom-out" : "block h-full w-full cursor-zoom-in"
              }
              onClick={() => setMagnified((m) => !m)}
            >
              {/* biome-ignore lint/performance/noImgElement: post images are plain URLs from markdown, not next/image sources. */}
              <img
                src={zoomed.src}
                alt={zoomed.alt}
                className={magnified ? "block w-full" : "block h-full w-full object-contain"}
              />
            </button>
          </div>
        )}
      </div>
    </dialog>
  );
}
