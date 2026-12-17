defmodule McpServerElixir.Protocol.McpToolsSigningTest do
  @moduledoc """
  The signing request tools (ADR-026): advertised only when enabled, never an
  approve or reject tool, sent through the gateway's request routes once, and
  a refusal's error code surfaced verbatim.
  """
  use ExUnit.Case, async: false

  alias McpServerElixir.Protocol.McpTools

  @signing [
    "signing_file_request",
    "signing_get_request",
    "signing_list_requests",
    "signing_cancel_request"
  ]

  setup do
    original_url = Application.get_env(:mcp_server_elixir, :core_url)
    on_exit(fn -> Application.put_env(:mcp_server_elixir, :core_url, original_url) end)
    :ok
  end

  defp names(config), do: config |> McpTools.list_tools() |> Enum.map(& &1.name)

  test "signing tools are listed only when enabled, and none approves or rejects" do
    enabled = names(%{signing_enabled: true, control_plane_enabled: true, system_admin: true})
    for name <- @signing, do: assert(name in enabled)

    refute Enum.any?(enabled, &(&1 =~ ~r/approve|reject/)),
           "an agent-facing server must never decide a signature"

    disabled = names(%{control_plane_enabled: true, system_admin: true})
    for name <- @signing, do: refute(name in disabled)
  end

  test "a signing tool call is refused when the tools are not enabled" do
    assert {:error, "Unknown tool: signing_get_request"} =
             McpTools.call_tool("signing_get_request", %{"request_id" => "r"}, %{})
  end

  test "filing computes digest and size from payload_base64 and sends one request" do
    start_core(201, %{"request_id" => "req-1", "state" => "pending"})

    {:ok, result} =
      McpTools.call_tool(
        "signing_file_request",
        %{
          "key_alias" => "longhand-skills",
          "purpose" => "longhand.skill.publish",
          "subject" => "pr-summary@1.2.0",
          "on_behalf_of" => %{"subject" => "user-7", "kind" => "agent"},
          "payload_base64" => Base.encode64("hello")
        },
        %{signing_enabled: true}
      )

    assert_receive {:requested, "POST", "/api/v1/signing/requests", body}
    sent = Jason.decode!(body)
    assert sent["payload_digest"] == :crypto.hash(:sha256, "hello") |> Base.encode16(case: :lower)
    assert sent["payload_size"] == 5
    refute Map.has_key?(sent, "payload_base64")

    [%{text: text}] = result.content
    assert %{"request_id" => "req-1", "created" => true} = Jason.decode!(text)
    refute_receive {:requested, _, _, _}, 100
  end

  test "a refusal surfaces the error code verbatim and is not retried" do
    start_core(403, %{"error" => "signing_role_required", "message" => "no request grant"})

    {:ok, result} =
      McpTools.call_tool("signing_cancel_request", %{"request_id" => "req-1"}, %{
        signing_enabled: true
      })

    assert result.isError
    [%{text: text}] = result.content
    assert text =~ "403 signing_role_required"
    assert_receive {:requested, "POST", "/api/v1/signing/requests/req-1/cancel", _}
    refute_receive {:requested, _, _, _}, 200
  end

  test "list passes its filters as query parameters" do
    start_core(200, %{"requests" => [], "next" => nil})

    {:ok, _} =
      McpTools.call_tool("signing_list_requests", %{"state" => "pending", "limit" => 5}, %{
        signing_enabled: true
      })

    assert_receive {:requested, "GET", path, _}
    assert path =~ "/api/v1/signing/requests?"
    assert path =~ "state=pending"
    assert path =~ "limit=5"
  end

  defp start_core(status, body) do
    {:ok, listen} =
      :gen_tcp.listen(0, [:binary, packet: :raw, active: false, reuseaddr: true, ip: {127, 0, 0, 1}])

    {:ok, port} = :inet.port(listen)
    parent = self()
    payload = Jason.encode!(body)
    spawn_link(fn -> accept_loop(listen, status, payload, parent) end)
    Application.put_env(:mcp_server_elixir, :core_url, "http://127.0.0.1:#{port}")
  end

  defp accept_loop(listen, status, payload, parent) do
    case :gen_tcp.accept(listen) do
      {:ok, sock} ->
        with {:ok, method, path, body} <- read_request(sock, "") do
          send(parent, {:requested, method, path, body})

          :gen_tcp.send(sock, [
            "HTTP/1.1 #{status} X\r\n",
            "content-type: application/json\r\n",
            "content-length: #{byte_size(payload)}\r\n\r\n",
            payload
          ])
        end

        :gen_tcp.close(sock)
        accept_loop(listen, status, payload, parent)

      _ ->
        :ok
    end
  end

  defp read_request(sock, acc) do
    with {:ok, data} <- :gen_tcp.recv(sock, 0, 5_000) do
      acc = acc <> data

      case String.split(acc, "\r\n\r\n", parts: 2) do
        [head, body] ->
          [request_line | headers] = String.split(head, "\r\n")
          [method, path | _] = String.split(request_line, " ")

          length =
            Enum.find_value(headers, 0, fn header ->
              case String.split(String.downcase(header), ":", parts: 2) do
                ["content-length", value] -> String.to_integer(String.trim(value))
                _ -> nil
              end
            end)

          if byte_size(body) >= length,
            do: {:ok, method, path, body},
            else: read_request(sock, acc)

        _ ->
          read_request(sock, acc)
      end
    end
  end
end
