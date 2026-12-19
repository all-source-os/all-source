"use client";

import { Button } from "@allsource/ui";
import type { Survey } from "posthog-js";
import { type FormEvent, useEffect, useState } from "react";
import {
  ANALYTICS_CONSENT_EVENT,
  type AnalyticsConsent,
  readAnalyticsConsent,
} from "@/lib/analytics-consent";
import {
  type AllowedSurveyQuestion,
  allowedQuestions,
  ratingRange,
  type SurveyAnswer,
  surveyAnswerProperties,
} from "@/lib/onboarding-survey";
import { initProductAnalytics, verifyWorkspace } from "@/lib/product-analytics";

type Client = NonNullable<Awaited<ReturnType<typeof initProductAnalytics>>>;

function QuestionField({
  question,
  value,
  onChange,
}: {
  question: AllowedSurveyQuestion;
  value: SurveyAnswer | undefined;
  onChange: (value: SurveyAnswer) => void;
}) {
  const name = `survey-${question.id}`;
  let options: Array<{ label: string; checked: boolean; select: () => void }>;
  let inputType: "radio" | "checkbox" = "radio";

  if (question.type === "rating") {
    const { min, max } = ratingRange(question);
    options = Array.from({ length: max - min + 1 }, (_, index) => min + index).map((score) => ({
      label: String(score),
      checked: value === score,
      select: () => onChange(score),
    }));
  } else if (question.type === "single_choice") {
    options = question.choices.map((choice) => ({
      label: choice,
      checked: value === choice,
      select: () => onChange(choice),
    }));
  } else {
    inputType = "checkbox";
    const chosen = Array.isArray(value) ? value : [];
    options = question.choices.map((choice) => ({
      label: choice,
      checked: chosen.includes(choice),
      select: () =>
        onChange(
          chosen.includes(choice) ? chosen.filter((item) => item !== choice) : [...chosen, choice]
        ),
    }));
  }

  return (
    <fieldset className="space-y-2">
      <legend className="text-sm font-medium">{question.question}</legend>
      <div className={question.type === "rating" ? "flex flex-wrap gap-2" : "space-y-1"}>
        {options.map((option) => (
          <label key={option.label} className="flex items-center gap-2 text-sm">
            <input type={inputType} name={name} checked={option.checked} onChange={option.select} />
            {option.label}
          </label>
        ))}
      </div>
    </fieldset>
  );
}

/**
 * Shows the first active PostHog survey to a visitor who allowed analytics,
 * rendering only choice and rating questions so no free text is collected.
 */
export function OnboardingSurvey() {
  const [client, setClient] = useState<Client | null>(null);
  const [survey, setSurvey] = useState<Survey | null>(null);
  const [answers, setAnswers] = useState<Record<string, SurveyAnswer>>({});
  const [sent, setSent] = useState(false);
  const [consent, setConsent] = useState<AnalyticsConsent | null>(null);

  useEffect(() => {
    setConsent(readAnalyticsConsent());
    const onChange = (event: Event) =>
      setConsent((event as CustomEvent<AnalyticsConsent | null>).detail);
    window.addEventListener(ANALYTICS_CONSENT_EVENT, onChange);
    return () => window.removeEventListener(ANALYTICS_CONSENT_EVENT, onChange);
  }, []);

  useEffect(() => {
    if (consent !== "granted") {
      setSurvey(null);
      return;
    }
    let cancelled = false;
    void initProductAnalytics().then((posthog) => {
      if (cancelled || !posthog) return;
      posthog.getActiveMatchingSurveys((surveys) => {
        if (cancelled) return;
        const match = surveys.find((candidate) => allowedQuestions(candidate).length > 0);
        if (!match) return;
        setClient(posthog);
        setSurvey(match);
      });
    });
    return () => {
      cancelled = true;
    };
  }, [consent]);

  if (!survey || !client) return null;

  if (sent) {
    return (
      <p className="mx-auto max-w-3xl text-center text-sm text-muted-foreground">
        Thanks, your answers help us improve onboarding.
      </p>
    );
  }

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (readAnalyticsConsent() !== "granted") return;
    // The answer carries $set, and posthog-js calls /flags with the distinct id
    // before before_send runs, so the workspace is confirmed or forgotten first.
    await verifyWorkspace();
    if (readAnalyticsConsent() !== "granted") return;
    client.capture("survey sent", surveyAnswerProperties(survey, answers));
    setSent(true);
  };

  return (
    <form
      aria-label="Onboarding survey"
      onSubmit={submit}
      className="mx-auto max-w-3xl space-y-4 rounded-xl border border-border bg-card p-6"
    >
      {allowedQuestions(survey).map((question) => (
        <QuestionField
          key={question.id}
          question={question}
          value={answers[question.id]}
          onChange={(value) => setAnswers((current) => ({ ...current, [question.id]: value }))}
        />
      ))}
      <div className="flex justify-end">
        <Button type="submit" size="sm">
          Send
        </Button>
      </div>
    </form>
  );
}
