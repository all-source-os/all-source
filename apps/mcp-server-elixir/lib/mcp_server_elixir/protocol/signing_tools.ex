defmodule McpServerElixir.Protocol.SigningTools do
  @moduledoc """
  MCP tools for approval-gated signing (ADR-026): file, get, list and cancel
  signature requests. There is no approve or reject tool: a human approves
  from the consumer's own admin page with a separate approve key.

  Advertised only when the operator turns them on with
  `ALLSOURCE_SIGNING_TOOLS=true` and configures a registered client key
  (`ALLSOURCE_CLIENT_SIGNING_KEY`) that the owner granted the `request` role.
  """

  alias McpServerElixir.Infrastructure.SigningClient

  @names [
    "signing_file_request",
    "signing_get_request",
    "signing_list_requests",
    "signing_cancel_request"
  ]

  @doc "The tool names this module serves."
  def names, do: @names

  @doc "Whether this server instance enables the signing tools."
  def enabled? do
    System.get_env("ALLSOURCE_SIGNING_TOOLS") == "true" and
      Application.get_env(:mcp_server_elixir, :client_assertion) not in [nil, false]
  end

  def tools do
    [
      %{
        name: "signing_file_request",
        description: """
        File a signature request: ask a human to approve signing an exact payload with one \
        of the tenant's signing keys. Nothing is signed until a human approves the same \
        payload in the consumer's admin page; this tool cannot approve.

        Pass the payload's lowercase hex SHA-256 as `payload_digest` and its length as \
        `payload_size`, or pass `payload_base64` and both are computed. Keep the exact \
        payload bytes: approval resends them.
        """,
        inputSchema: %{
          type: "object",
          properties: %{
            key_alias: %{type: "string", description: "Signing key alias, e.g. longhand-skills"},
            purpose: %{type: "string", description: "Consumer label, e.g. longhand.skill.publish"},
            subject: %{type: "string", description: "What is signed, e.g. pr-summary@1.2.0"},
            payload_digest: %{type: "string", description: "Lowercase hex SHA-256 of the payload"},
            payload_size: %{type: "integer", description: "Payload length in bytes"},
            payload_base64: %{type: "string", description: "The payload, standard base64"},
            on_behalf_of: %{
              type: "object",
              properties: %{
                subject: %{type: "string"},
                kind: %{type: "string", enum: ["agent", "human"]}
              },
              required: ["subject", "kind"]
            },
            expires_in_seconds: %{
              type: "integer",
              description: "60 to 604800; default 72 hours"
            },
            client_request_id: %{
              type: "string",
              description: "Makes a retry of this filing return the same request"
            }
          },
          required: ["key_alias", "purpose", "subject", "on_behalf_of"]
        }
      },
      %{
        name: "signing_get_request",
        description:
          "Read one signature request: its state (pending, issued, rejected, cancelled, " <>
            "expired), the signature once issued, and its history.",
        inputSchema: %{
          type: "object",
          properties: %{request_id: %{type: "string"}},
          required: ["request_id"]
        }
      },
      %{
        name: "signing_list_requests",
        description:
          "List signature requests, oldest first. Filter by state or purpose; pass `next` " <>
            "from the previous page as `after`.",
        inputSchema: %{
          type: "object",
          properties: %{
            state: %{
              type: "string",
              enum: ["pending", "issued", "rejected", "cancelled", "expired"]
            },
            purpose: %{type: "string"},
            limit: %{type: "integer", minimum: 1, maximum: 100},
            after: %{type: "string"}
          }
        }
      },
      %{
        name: "signing_cancel_request",
        description: "Cancel a pending signature request this client filed.",
        inputSchema: %{
          type: "object",
          properties: %{request_id: %{type: "string"}},
          required: ["request_id"]
        }
      }
    ]
  end

  @doc "Run one signing tool; the result is MCP tool content."
  def call("signing_file_request", args) do
    case file_body(args) do
      {:ok, body} ->
        case SigningClient.file_request(body) do
          {:ok, request, created} -> text(Map.put(request, "created", created))
          {:error, refusal} -> error(refusal)
        end

      {:invalid, message} ->
        {:error, message}
    end
  end

  def call("signing_get_request", %{"request_id" => id}),
    do: respond(SigningClient.get_request(id))

  def call("signing_list_requests", args) do
    args
    |> Map.take(["state", "purpose", "limit", "after"])
    |> SigningClient.list_requests()
    |> respond()
  end

  def call("signing_cancel_request", %{"request_id" => id}),
    do: respond(SigningClient.cancel_request(id))

  def call(name, _args), do: {:error, "#{name}: missing required arguments"}

  defp file_body(args) do
    base =
      Map.take(args, [
        "key_alias",
        "purpose",
        "subject",
        "on_behalf_of",
        "expires_in_seconds",
        "client_request_id",
        "payload_digest",
        "payload_size"
      ])

    case Map.get(args, "payload_base64") do
      nil ->
        if Map.has_key?(base, "payload_digest") and Map.has_key?(base, "payload_size"),
          do: {:ok, base},
          else: {:invalid, "pass payload_digest and payload_size, or payload_base64"}

      encoded ->
        case Base.decode64(encoded) do
          {:ok, payload} ->
            digest = :crypto.hash(:sha256, payload) |> Base.encode16(case: :lower)

            {:ok,
             Map.merge(base, %{"payload_digest" => digest, "payload_size" => byte_size(payload)})}

          :error ->
            {:invalid, "payload_base64 is not standard base64"}
        end
    end
  end

  defp respond({:ok, body}), do: text(body)
  defp respond({:error, refusal}), do: error(refusal)

  defp text(body), do: {:ok, %{content: [%{type: "text", text: Jason.encode!(body)}]}}

  defp error(%{status: status, code: code, message: message}) do
    {:ok, %{content: [%{type: "text", text: "#{status} #{code}: #{message}"}], isError: true}}
  end
end
