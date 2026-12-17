import { AllSourceError } from "./types";

/**
 * Approval-gated signing (ADR-026): a request key files a signature request
 * over a payload's digest; an approve key, used only from a human session,
 * resends the exact payload and receives the signature. Admin calls (keys
 * and grants) are made only by `tooling/signing-admin`.
 */

export type SignatureRequestState = "pending" | "issued" | "rejected" | "cancelled" | "expired";

/** A registered client key as Core sees it. */
export interface SigningPrincipal {
  client_id: string;
  thumbprint: string;
}

export interface SigningApprover extends SigningPrincipal {
  subject: string;
  display: string;
  session_kind: string;
}

export interface SignatureRequestHistoryEntry {
  type: "requested" | "issued" | "rejected" | "cancelled" | "expired";
  at: string;
  /** A principal, an admin name, or `"sweeper"`. */
  by: unknown;
}

export interface SignatureRequest {
  request_id: string;
  state: SignatureRequestState;
  key_alias: string;
  key_id: string;
  purpose: string;
  subject: string;
  payload_digest: string;
  payload_size: number;
  client_request_id: string | null;
  requester: SigningPrincipal;
  on_behalf_of: { subject: string; kind: "agent" | "human" };
  expires_at: string;
  requested_at: string;
  decided_at?: string;
  approver?: SigningApprover;
  reason?: string;
  /** Standard base64 of the 64-byte Ed25519 signature, once issued. */
  signature?: string;
  /** Standard base64 of the 32-byte public key, once issued. */
  public_key?: string;
  history: SignatureRequestHistoryEntry[];
}

export interface SigningKey {
  key_id: string;
  alias: string;
  algorithm: "Ed25519";
  status: "active" | "disabled";
  origin: "created" | "imported";
  public_key: string;
  created_by: string;
  created_at: string;
}

export interface FileSignatureRequestParams {
  keyAlias: string;
  /** Lowercase hex SHA-256 of the payload bytes. */
  payloadDigest: string;
  payloadSize: number;
  purpose: string;
  subject: string;
  onBehalfOf: { subject: string; kind: "agent" | "human" };
  expiresInSeconds?: number;
  clientRequestId?: string;
}

export interface FiledSignatureRequest {
  request: SignatureRequest;
  /** `false` when Core returned an existing pending request for the same `clientRequestId`. */
  created: boolean;
}

export interface ListSignatureRequestsParams {
  state?: SignatureRequestState;
  purpose?: string;
  limit?: number;
  after?: string;
}

export interface SignatureRequestPage {
  requests: SignatureRequest[];
  next: string | null;
}

/** The human the consumer asserts approved; `sessionKind` must be `"human"`. */
export interface ApproverParams {
  subject: string;
  display: string;
  sessionKind: "human";
}

export interface ApproveSignatureRequestParams {
  payloadDigest: string;
  /** The exact bytes filed; sent as standard base64. */
  payload: Uint8Array;
  approver: ApproverParams;
}

export interface RejectSignatureRequestParams {
  payloadDigest: string;
  reason: string;
  approver: ApproverParams;
}

/** A signing refusal; `code` is Core's or the gateway's `error` code. */
export class SigningError extends AllSourceError {
  constructor(message: string, status: number, body: unknown, retryAfterMs?: number) {
    super(message, status, body, retryAfterMs);
    this.name = "SigningError";
  }
}

/** The typed error for a refusal that carries an `error` code. */
export function signingError(error: AllSourceError): SigningError {
  const body = error.body;
  const message =
    typeof body === "object" && body !== null && typeof (body as Record<string, unknown>).message === "string"
      ? ((body as Record<string, unknown>).message as string)
      : error.message;
  return new SigningError(message, error.status, body, error.retryAfterMs);
}

export function fileBody(params: FileSignatureRequestParams): Record<string, unknown> {
  const body: Record<string, unknown> = {
    key_alias: params.keyAlias,
    payload_digest: params.payloadDigest,
    payload_size: params.payloadSize,
    purpose: params.purpose,
    subject: params.subject,
    on_behalf_of: params.onBehalfOf,
  };
  if (params.expiresInSeconds !== undefined) body.expires_in_seconds = params.expiresInSeconds;
  if (params.clientRequestId !== undefined) body.client_request_id = params.clientRequestId;
  return body;
}

function approverBody(approver: ApproverParams): Record<string, string> {
  return { subject: approver.subject, display: approver.display, session_kind: approver.sessionKind };
}

function base64(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

export function approveBody(params: ApproveSignatureRequestParams): Record<string, unknown> {
  return {
    payload_digest: params.payloadDigest,
    payload: base64(params.payload),
    approver: approverBody(params.approver),
  };
}

export function rejectBody(params: RejectSignatureRequestParams): Record<string, unknown> {
  return {
    payload_digest: params.payloadDigest,
    reason: params.reason,
    approver: approverBody(params.approver),
  };
}

export function requestPath(id: string, action?: "approve" | "reject" | "cancel"): string {
  const base = `/api/v1/signing/requests/${encodeURIComponent(id)}`;
  return action ? `${base}/${action}` : base;
}
