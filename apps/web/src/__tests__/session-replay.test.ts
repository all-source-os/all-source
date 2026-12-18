import { describe, expect, it, vi } from "vitest";
import { isReplayRoute, REPLAY_RECORDING_CONFIG, syncSessionReplay } from "@/lib/session-replay";

function fakePostHog(recording = false) {
  return {
    sessionRecordingStarted: vi.fn(() => recording),
    startSessionRecording: vi.fn(),
    stopSessionRecording: vi.fn(),
  };
}

describe("session replay gating", () => {
  it("names only the two onboarding routes", () => {
    expect(isReplayRoute("/onboarding")).toBe(true);
    expect(isReplayRoute("/dashboard/demo/onboarding")).toBe(true);
    expect(isReplayRoute("/pricing")).toBe(false);
    expect(isReplayRoute("/onboarding-evil")).toBe(false);
    expect(isReplayRoute("/dashboard")).toBe(false);
  });

  it("records a consented visitor on an onboarding route", () => {
    const posthog = fakePostHog();
    syncSessionReplay(posthog, "/onboarding", "granted");
    expect(posthog.startSessionRecording).toHaveBeenCalledTimes(1);
  });

  it("never records off-route, even with consent", () => {
    const posthog = fakePostHog();
    syncSessionReplay(posthog, "/pricing", "granted");
    expect(posthog.startSessionRecording).not.toHaveBeenCalled();
  });

  it("never records without consent, even on-route", () => {
    for (const consent of [null, "denied"] as const) {
      const posthog = fakePostHog();
      syncSessionReplay(posthog, "/onboarding", consent);
      expect(posthog.startSessionRecording).not.toHaveBeenCalled();
    }
  });

  it("stops a running recording on leaving the route or withdrawing consent", () => {
    const leaving = fakePostHog(true);
    syncSessionReplay(leaving, "/dashboard", "granted");
    expect(leaving.stopSessionRecording).toHaveBeenCalledTimes(1);

    const withdrawn = fakePostHog(true);
    syncSessionReplay(withdrawn, "/onboarding", "denied");
    expect(withdrawn.stopSessionRecording).toHaveBeenCalledTimes(1);
  });

  it("masks every input and blocks marked elements, with network and console off", () => {
    expect(REPLAY_RECORDING_CONFIG).toEqual({
      session_recording: {
        maskAllInputs: true,
        maskTextSelector: "[data-ph-mask]",
        blockSelector: ".ph-no-capture",
        recordHeaders: false,
        recordBody: false,
      },
      enable_recording_console_log: false,
    });
    expect(Object.isFrozen(REPLAY_RECORDING_CONFIG.session_recording)).toBe(true);
  });
});
