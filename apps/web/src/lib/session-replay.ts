import type { AnalyticsConsent } from "@/lib/analytics-consent";

const REPLAY_ROUTES = new Set(["/onboarding", "/dashboard/demo/onboarding"]);

/**
 * Passed to posthog.init. Every element that shows an API key, a tenant id, a
 * curl command or an email address carries `ph-no-capture`, so the recorder
 * replaces it with a placeholder.
 */
export const REPLAY_RECORDING_CONFIG = Object.freeze({
  session_recording: Object.freeze({
    maskAllInputs: true,
    maskTextSelector: "[data-ph-mask]",
    blockSelector: ".ph-no-capture",
    recordHeaders: false,
    recordBody: false,
  }),
  enable_recording_console_log: false,
});

export function isReplayRoute(pathname: string): boolean {
  return REPLAY_ROUTES.has(pathname);
}

interface ReplayClient {
  sessionRecordingStarted(): boolean;
  startSessionRecording(): void;
  stopSessionRecording(): void;
}

/** Records only a consented visitor, and only on the onboarding routes. */
export function syncSessionReplay(
  posthog: ReplayClient,
  pathname: string,
  consent: AnalyticsConsent | null
): void {
  if (consent === "granted" && isReplayRoute(pathname)) {
    posthog.startSessionRecording();
  } else if (posthog.sessionRecordingStarted()) {
    posthog.stopSessionRecording();
  }
}
