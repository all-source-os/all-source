import type { Survey, SurveyQuestion } from "posthog-js";

export type AllowedSurveyQuestion = Extract<
  SurveyQuestion,
  { type: "single_choice" | "multiple_choice" | "rating" }
> & { id: string };

export type SurveyAnswer = string | number | string[];

const ALLOWED_TYPES = new Set(["single_choice", "multiple_choice", "rating"]);

/** Choice and rating questions only: no question type that collects free text is ever shown. */
export function allowedQuestions(survey: Survey): AllowedSurveyQuestion[] {
  return (survey.questions ?? []).filter(
    (question): question is AllowedSurveyQuestion =>
      ALLOWED_TYPES.has(question.type) && typeof question.id === "string"
  );
}

export function ratingRange(question: Extract<AllowedSurveyQuestion, { type: "rating" }>) {
  // PostHog's 10-point scale is the 0-10 NPS scale; the smaller ones start at 1.
  return { min: question.scale === 10 ? 0 : 1, max: question.scale };
}

function validAnswer(question: AllowedSurveyQuestion, answer: unknown): SurveyAnswer | undefined {
  if (question.type === "rating") {
    const { min, max } = ratingRange(question);
    return Number.isInteger(answer) && (answer as number) >= min && (answer as number) <= max
      ? (answer as number)
      : undefined;
  }
  if (question.type === "single_choice") {
    return typeof answer === "string" && question.choices.includes(answer) ? answer : undefined;
  }
  if (!Array.isArray(answer)) return undefined;
  const chosen = answer.filter(
    (value): value is string => typeof value === "string" && question.choices.includes(value)
  );
  return chosen.length > 0 ? chosen : undefined;
}

/** The key PostHog's survey results read (`getSurveyResponseKey` in @posthog/core). */
export function surveyResponseKey(questionId: string): string {
  return `$survey_response_${questionId}`;
}

/**
 * The properties of a `survey sent` event: the survey id and, per allowed
 * question, a value that is one of its configured choices or an integer on its
 * rating scale. Anything else is dropped.
 */
export function surveyAnswerProperties(
  survey: Survey,
  answers: Record<string, unknown>
): Record<string, SurveyAnswer> {
  const properties: Record<string, SurveyAnswer> = { $survey_id: survey.id };
  for (const question of allowedQuestions(survey)) {
    const value = validAnswer(question, answers[question.id]);
    if (value !== undefined) properties[surveyResponseKey(question.id)] = value;
  }
  return properties;
}
