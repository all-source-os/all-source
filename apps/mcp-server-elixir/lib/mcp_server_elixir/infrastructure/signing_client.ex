defmodule McpServerElixir.Infrastructure.SigningClient do
  @moduledoc """
  The approval-gated signing request routes (ADR-026) this server may call:
  file, get, list and cancel. Approve and reject are deliberately absent: an
  agent-facing server never decides a signature.

  Calls go to the gateway with the operator's registered client key
  (`CoreCredentials`), which the owner granted the `request` role. Nothing is
  retried, so a filing or cancel is sent exactly once per tool call, and each
  write carries its own newly minted assertion.
  """

  alias McpServerElixir.Infrastructure.CoreCredentials

  use Tesla

  @default_base_url "http://localhost:3900"
  @timeout 30_000
  @requests "/api/v1/signing/requests"

  adapter(Tesla.Adapter.Hackney, pool: false, recv_timeout: @timeout)

  plug(
    Tesla.Middleware.BaseUrl,
    Application.get_env(:mcp_server_elixir, :core_url, @default_base_url)
  )

  plug(Tesla.Middleware.JSON)
  plug(Tesla.Middleware.Timeout, timeout: @timeout)
  plug(CoreCredentials)

  @doc "File a request. `{:ok, request, created?}` on 201 or an idempotent 200."
  def file_request(body) when is_map(body) do
    case post(@requests, body, opts: [single_use_credential: true]) do
      {:ok, %Tesla.Env{status: status, body: request}} when status in [200, 201] ->
        {:ok, request, status == 201}

      other ->
        refusal("POST", @requests, other)
    end
  end

  def get_request(request_id) do
    path = @requests <> "/" <> segment(request_id)
    path |> get() |> answer("GET", path)
  end

  def list_requests(params) when is_map(params) do
    query =
      params
      |> Enum.reject(fn {_k, v} -> is_nil(v) end)
      |> Enum.map(fn {k, v} -> {k, to_string(v)} end)

    @requests |> get(query: query) |> answer("GET", @requests)
  end

  def cancel_request(request_id) do
    path = @requests <> "/" <> segment(request_id) <> "/cancel"
    path |> post(%{}, opts: [single_use_credential: true]) |> answer("POST", path)
  end

  defp answer({:ok, %Tesla.Env{status: 200, body: body}}, _method, _path), do: {:ok, body}
  defp answer(other, method, path), do: refusal(method, path, other)

  # The gateway's or Core's `error` code is surfaced verbatim, so the agent
  # sees e.g. `signing_role_required` or `signing_rate_limited`.
  defp refusal(_method, _path, {:ok, %Tesla.Env{status: status, body: %{"error" => code} = body}}) do
    {:error, %{status: status, code: code, message: Map.get(body, "message", code)}}
  end

  defp refusal(method, path, {:ok, %Tesla.Env{status: status}}) do
    {:error,
     %{status: status, code: "http_#{status}", message: "#{method} #{path} answered #{status}"}}
  end

  defp refusal(method, path, {:error, reason}) do
    {:error,
     %{status: 0, code: "unreachable", message: "#{method} #{path} failed: #{inspect(reason)}"}}
  end

  defp segment(value), do: URI.encode(to_string(value), &URI.char_unreserved?/1)
end
