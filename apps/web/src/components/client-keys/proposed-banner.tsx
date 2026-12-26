"use client";

import { Button } from "@allsource/ui";
import { Bot } from "lucide-react";

/** Marks form values that came from an agent's proposal link, not from the owner. */
export function ProposedBanner({ action, onDiscard }: { action: string; onDiscard: () => void }) {
  return (
    <div
      role="status"
      data-testid="agent-proposal"
      className="flex items-start gap-3 rounded-md border border-amber-500/40 bg-amber-500/5 p-3 text-sm"
    >
      <Bot className="mt-0.5 h-4 w-4 shrink-0 text-amber-600" aria-hidden="true" />
      <div className="flex-1">
        <p className="font-medium">Proposed by an agent</p>
        <p className="mt-0.5 text-muted-foreground">
          An AI agent filled in this form. Check every field before you continue: nothing is saved
          until you click {action}.
        </p>
      </div>
      <Button size="sm" variant="ghost" onClick={onDiscard}>
        Discard
      </Button>
    </div>
  );
}
