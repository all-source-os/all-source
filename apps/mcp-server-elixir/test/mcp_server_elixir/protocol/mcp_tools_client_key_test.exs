defmodule McpServerElixir.Protocol.McpToolsClientKeyTest do
  @moduledoc """
  The client-key propose tools (ADR-022): listed in every mode, never a
  register or revoke tool, refuse private key material, http URLs and unknown
  scopes, make no network call, and build exactly the links in
  docs/contracts/client-key-proposal/fixtures.json that the dashboard parses.
  """
  use ExUnit.Case, async: false

  alias McpServerElixir.Protocol.McpTools

  @fixtures Path.expand(
              "../../../../../docs/contracts/client-key-proposal/fixtures.json",
              __DIR__
            )
  @x "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU"
  @y "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0"
  @jwk %{"kty" => "EC", "crv" => "P-256", "x" => @x, "y" => @y}

  setup do
    original = System.get_env("ALLSOURCE_DASHBOARD_URL")
    System.delete_env("ALLSOURCE_DASHBOARD_URL")

    on_exit(fn ->
      if original,
        do: System.put_env("ALLSOURCE_DASHBOARD_URL", original),
        else: System.delete_env("ALLSOURCE_DASHBOARD_URL")
    end)

    :ok
  end

  defp names(config), do: config |> McpTools.list_tools() |> Enum.map(& &1.name)

  defp call(name, args, state \\ %{read_only: true}) do
    {:ok, result} = McpTools.call_tool(name, args, state)
    [%{text: text}] = result.content
    {Map.get(result, :isError, false), text}
  end

  defp fixture(name) do
    @fixtures
    |> File.read!()
    |> Jason.decode!()
    |> Map.fetch!("valid")
    |> Enum.find(&(&1["name"] == name))
  end

  defp param(url),
    do: url |> URI.parse() |> Map.fetch!(:query) |> URI.decode_query() |> Map.fetch!("propose")

  test "propose tools are listed in every mode and none registers or revokes" do
    for config <- [%{}, %{read_only: true}, %{control_plane_enabled: true, system_admin: true}] do
      listed = names(config)
      assert "client_key_propose" in listed
      assert "client_key_source_propose" in listed
    end

    refute Enum.any?(names(%{control_plane_enabled: true, system_admin: true}), fn name ->
             name =~ ~r/client_key/ and name =~ ~r/register|revoke|delete|set_source/
           end),
           "an agent-facing server must never register or revoke a client key"
  end

  test "a public JWK proposal builds the shared fixture link and registers nothing" do
    {false, text} =
      call("client_key_propose", %{
        "client_id" => "billing-worker",
        "jwk" => Map.put(@jwk, "kid", "ignored"),
        "scopes" => ["events:write", "events:read"]
      })

    body = Jason.decode!(text)
    assert body["proposed"] == true
    assert body["registered"] == false
    assert body["owner_instruction"] =~ "click Register key"

    assert String.starts_with?(
             body["dashboard_url"],
             "https://all-source.xyz/dashboard/client-keys?propose="
           )

    expected = fixture("client key")
    assert param(body["dashboard_url"]) == expected["param"]

    assert expected["param"] |> Base.url_decode64!(padding: false) |> Jason.decode!() ==
             expected["proposal"]
  end

  test "a JWKS source proposal builds the shared fixture link" do
    {false, text} =
      call("client_key_source_propose", %{
        "jwks_uri" => "https://keys.example.com/.well-known/jwks.json",
        "client_id" => "billing-worker",
        "scopes" => ["events:read"]
      })

    body = Jason.decode!(text)
    assert param(body["dashboard_url"]) == fixture("jwks source")["param"]
    assert body["owner_instruction"] =~ "click Add source"
  end

  test "ALLSOURCE_DASHBOARD_URL points the link at another dashboard" do
    System.put_env("ALLSOURCE_DASHBOARD_URL", "http://localhost:3000/")

    {false, text} =
      call("client_key_propose", %{"client_id" => "c", "jwk" => @jwk, "scopes" => ["events:read"]})

    assert Jason.decode!(text)["dashboard_url"] =~
             ~r{\Ahttp://localhost:3000/dashboard/client-keys\?propose=}
  end

  for member <- ["d", "p", "q", "dp", "dq", "qi", "oth", "k"] do
    test "a JWK carrying #{member} is refused and its value never echoed" do
      {true, text} =
        call("client_key_propose", %{
          "client_id" => "billing-worker",
          "jwk" => Map.put(@jwk, unquote(member), "TOP-SECRET-VALUE"),
          "scopes" => ["events:read"]
        })

      assert text =~ "private key material (#{unquote(member)})"
      assert text =~ "Treat this private key as exposed"
      refute text =~ "TOP-SECRET-VALUE"
      refute text =~ "dashboard"
    end
  end

  test "invalid input is refused" do
    cases = [
      {"client_key_propose", %{"client_id" => "c", "jwk" => @jwk, "scopes" => ["admin"]},
       "unsupported scopes"},
      {"client_key_propose", %{"client_id" => "c", "jwk" => @jwk, "scopes" => []},
       "non-empty subset"},
      {"client_key_propose",
       %{"client_id" => "has space", "jwk" => @jwk, "scopes" => ["events:read"]}, "client_id"},
      {"client_key_propose",
       %{"client_id" => "c", "jwk" => %{@jwk | "crv" => "P-384"}, "scopes" => ["events:read"]},
       "P-256"},
      {"client_key_propose", %{"client_id" => "c", "scopes" => ["events:read"]}, "jwk is required"},
      {"client_key_source_propose",
       %{
         "jwks_uri" => "http://keys.example.com/jwks.json",
         "client_id" => "c",
         "scopes" => ["events:read"]
       }, "https"},
      {"client_key_source_propose",
       %{
         "jwks_uri" => "https://u:p@keys.example.com/jwks.json",
         "client_id" => "c",
         "scopes" => ["events:read"]
       }, "user info"},
      {"client_key_source_propose",
       %{
         "jwks_uri" => "https://keys.example.com/j",
         "client_id" => "c",
         "scopes" => ["events:read"],
         "revoke_missing" => "yes"
       }, "revoke_missing"},
      {"client_key_source_propose", %{}, "jwks_uri is required"}
    ]

    for {tool, args, reason} <- cases do
      {error?, text} = call(tool, args)
      assert error?, "#{tool} accepted #{inspect(args)}"
      assert text =~ "refused: "
      assert text =~ reason
    end
  end

  test "proposing makes no network call" do
    original = Application.get_env(:mcp_server_elixir, :control_url)
    Application.put_env(:mcp_server_elixir, :control_url, "http://127.0.0.1:1")
    on_exit(fn -> Application.put_env(:mcp_server_elixir, :control_url, original) end)

    {false, _} =
      call(
        "client_key_propose",
        %{"client_id" => "c", "jwk" => @jwk, "scopes" => ["events:read"]},
        %{
          control_plane_enabled: true
        }
      )
  end
end
