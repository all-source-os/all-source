"use client";

import { useEffect } from "react";

const LABEL = "Copy";
const DONE = "Copied";

// Adds a Copy button to every code block in the post body. The blocks come
// from server-rendered HTML React does not reconcile, so the buttons are
// added to the DOM directly, as DiagramZoom does for images.
export function CodeCopy() {
  useEffect(() => {
    const added: HTMLElement[] = [];
    for (const pre of document.querySelectorAll<HTMLPreElement>("article pre")) {
      if (pre.parentElement?.dataset.codeCopy !== undefined) continue;
      // The wrapper holds the button so it stays put while a long line scrolls.
      const wrap = document.createElement("div");
      wrap.dataset.codeCopy = "";
      wrap.className = "relative";
      pre.replaceWith(wrap);
      wrap.append(pre);
      // Room above the first line, so the button never covers text.
      pre.style.paddingTop = "2.75rem";

      const button = document.createElement("button");
      button.type = "button";
      button.textContent = LABEL;
      button.setAttribute("aria-label", "Copy code to clipboard");
      button.className =
        "absolute top-2 right-2 rounded border bg-background/90 px-2 py-1 font-medium text-foreground text-xs hover:bg-muted";
      let reset: ReturnType<typeof setTimeout> | undefined;
      button.addEventListener("click", async () => {
        const text = (pre.querySelector("code") ?? pre).textContent ?? "";
        try {
          await navigator.clipboard.writeText(text.replace(/\n$/, ""));
          button.textContent = DONE;
        } catch {
          // No clipboard access (an insecure origin, a denied permission):
          // select the block so the reader's own copy shortcut takes it.
          button.textContent = "Selected";
          const range = document.createRange();
          range.selectNodeContents(pre);
          const selection = window.getSelection();
          selection?.removeAllRanges();
          selection?.addRange(range);
        }
        clearTimeout(reset);
        reset = setTimeout(() => {
          button.textContent = LABEL;
        }, 2000);
      });
      wrap.append(button);
      added.push(wrap);
    }
    return () => {
      for (const wrap of added) {
        const pre = wrap.querySelector("pre");
        if (pre) wrap.replaceWith(pre);
      }
    };
  }, []);

  return null;
}
