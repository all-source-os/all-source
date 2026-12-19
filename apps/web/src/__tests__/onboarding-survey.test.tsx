import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { OnboardingSurvey } from "@/components/onboarding-survey";
import { writeAnalyticsConsent } from "@/lib/analytics-consent";
import { surveyAnswerProperties } from "@/lib/onboarding-survey";

const surveys = vi.hoisted(() => ({ list: [] as unknown[] }));
const posthog = vi.hoisted(() => ({
  capture: vi.fn(),
  getActiveMatchingSurveys: vi.fn((callback: (s: unknown[]) => void) => callback(surveys.list)),
}));
const verifyWorkspace = vi.hoisted(() => vi.fn(() => Promise.resolve()));
vi.mock("@/lib/product-analytics", () => ({
  initProductAnalytics: () => Promise.resolve(posthog),
  verifyWorkspace,
}));

const SURVEY = {
  id: "srv-1",
  name: "Onboarding",
  questions: [
    { id: "q-open", type: "open", question: "Anything else?" },
    {
      id: "q-source",
      type: "single_choice",
      question: "What brought you here?",
      choices: ["Docs", "A friend"],
    },
    { id: "q-link", type: "link", question: "Read more", link: "https://x.test" },
    { id: "q-rate", type: "rating", question: "How clear is setup?", scale: 5 },
    {
      id: "q-use",
      type: "multiple_choice",
      question: "What will you build?",
      choices: ["Agents", "Audit log"],
    },
  ],
};

function stubStorage(initial: Record<string, string> = {}) {
  const store = new Map(Object.entries(initial));
  vi.stubGlobal("localStorage", {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => store.set(k, v),
    removeItem: (k: string) => store.delete(k),
  });
}

describe("surveyAnswerProperties", () => {
  it("keeps only values from each question's choices or scale, under pinned keys", () => {
    const props = surveyAnswerProperties(SURVEY as never, {
      "q-open": "free text with my email a@b.c",
      "q-source": "Somewhere else",
      "q-rate": 9,
      "q-use": ["Agents", "Crypto"],
      "q-link": "clicked",
    });
    expect(props).toEqual({ $survey_id: "srv-1", "$survey_response_q-use": ["Agents"] });
  });

  it("admits an in-choice single answer and an in-scale rating", () => {
    const props = surveyAnswerProperties(SURVEY as never, { "q-source": "Docs", "q-rate": 4 });
    expect(props).toEqual({
      $survey_id: "srv-1",
      "$survey_response_q-source": "Docs",
      "$survey_response_q-rate": 4,
    });
  });
});

describe("OnboardingSurvey", () => {
  beforeEach(() => {
    surveys.list = [SURVEY];
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.clearAllMocks();
  });

  it("asks nothing without consent", async () => {
    stubStorage();
    render(<OnboardingSurvey />);
    await act(async () => {});
    expect(posthog.getActiveMatchingSurveys).not.toHaveBeenCalled();
    expect(screen.queryByRole("form")).toBeNull();
  });

  it("renders only choice and rating questions", async () => {
    stubStorage({ "allsource.analytics-consent.v1": "granted" });
    render(<OnboardingSurvey />);
    await act(async () => {});
    expect(screen.getByText("What brought you here?")).toBeInTheDocument();
    expect(screen.getByText("How clear is setup?")).toBeInTheDocument();
    expect(screen.getByText("What will you build?")).toBeInTheDocument();
    expect(screen.queryByText("Anything else?")).toBeNull();
    expect(screen.queryByText("Read more")).toBeNull();
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("sends the chosen answers as survey sent", async () => {
    stubStorage({ "allsource.analytics-consent.v1": "granted" });
    render(<OnboardingSurvey />);
    await act(async () => {});
    fireEvent.click(screen.getByRole("radio", { name: "Docs" }));
    fireEvent.click(screen.getByRole("radio", { name: "4" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Agents" }));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await act(async () => {});
    // The answer carries $set, which makes posthog-js call /flags, so the
    // workspace is confirmed or forgotten first.
    expect(verifyWorkspace).toHaveBeenCalled();
    expect(verifyWorkspace.mock.invocationCallOrder[0]).toBeLessThan(
      posthog.capture.mock.invocationCallOrder[0] ?? 0
    );
    expect(posthog.capture).toHaveBeenCalledWith("survey sent", {
      $survey_id: "srv-1",
      "$survey_response_q-source": "Docs",
      "$survey_response_q-rate": 4,
      "$survey_response_q-use": ["Agents"],
    });
    expect(screen.queryByRole("button", { name: "Send" })).toBeNull();
  });

  it("appears when consent is granted on the page and leaves when it is withdrawn", async () => {
    stubStorage();
    render(<OnboardingSurvey />);
    await act(async () => {});
    expect(screen.queryByText("What brought you here?")).toBeNull();

    await act(async () => {
      writeAnalyticsConsent("granted");
    });
    expect(screen.getByText("What brought you here?")).toBeInTheDocument();

    await act(async () => {
      writeAnalyticsConsent("denied");
    });
    expect(screen.queryByText("What brought you here?")).toBeNull();
    expect(posthog.capture).not.toHaveBeenCalled();
  });

  it("renders nothing when no survey has an allowed question", async () => {
    stubStorage({ "allsource.analytics-consent.v1": "granted" });
    surveys.list = [{ id: "srv-2", name: "x", questions: [SURVEY.questions[0]] }];
    const { container } = render(<OnboardingSurvey />);
    await act(async () => {});
    expect(container).toBeEmptyDOMElement();
  });
});
