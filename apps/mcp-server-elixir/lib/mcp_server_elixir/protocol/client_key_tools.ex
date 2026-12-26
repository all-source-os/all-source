defmodule McpServerElixir.Protocol.ClientKeyTools do
  @moduledoc """
  MCP tools that propose a client-key registration (ADR-022). They validate the
  agent's input, make no Control Plane call, and return a dashboard link that
  fills the Client Keys form. Only the tenant's owner, signed in to the
  dashboard, registers the key by clicking Register key or Add source: a machine
  credential never registers or revokes keys.

  Link format and shared fixtures: docs/contracts/client-key-proposal/README.md.
  The dashboard parser is `parseProposal` in apps/web/src/lib/client-keys.ts.
  """

  @names ["client_key_propose", "client_key_source_propose"]

  # Order matches CLIENT_KEY_SCOPES on the dashboard.
  @scopes [
    "events:read",
    "events:write",
    "queries:execute",
    "projections:read",
    "projections:write",
    "schemas:read",
    "schemas:write"
  ]

  # RFC 7518 private and symmetric members.
  @private_members ["d", "p", "q", "dp", "dq", "qi", "oth", "k"]

  @max_param 2048
  @default_dashboard "https://all-source.xyz"

  @doc "The tool names this module serves."
  def names, do: @names

  def tools do
    [
      %{
        name: "client_key_propose",
        description: """
        Propose registering a service's P-256 public key as a client key. Makes no change: \
        returns a dashboard link that fills the Client Keys form, and the workspace owner \
        registers it with one click in their own signed-in session. Pass the PUBLIC JWK only \
        (kty, crv, x, y). Never pass or ask for the private key; a JWK with d, p, q, dp, dq, \
        qi, oth or k is refused. Generate the keypair where the service runs, e.g. \
        `openssl ecparam -name prime256v1 -genkey -noout | openssl pkcs8 -topk8 -nocrypt -out client-key.pem`.
        """,
        inputSchema: %{
          type: "object",
          properties: %{
            client_id: %{
              type: "string",
              description: "The assertion iss: 1-200 of A-Z a-z 0-9 . _ @ : / -"
            },
            jwk: %{
              type: "object",
              description: "Public P-256 JWK: {kty: EC, crv: P-256, x, y}",
              properties: %{
                kty: %{type: "string", enum: ["EC"]},
                crv: %{type: "string", enum: ["P-256"]},
                x: %{type: "string"},
                y: %{type: "string"}
              },
              required: ["kty", "crv", "x", "y"]
            },
            scopes: scopes_schema()
          },
          required: ["client_id", "jwk", "scopes"]
        }
      },
      %{
        name: "client_key_source_propose",
        description: """
        Propose a JWKS URL that AllSource reads hourly to register the service's public keys. \
        Makes no change: returns a dashboard link that fills the JWKS source form, and the \
        workspace owner saves it in their own signed-in session. The URL must be https.
        """,
        inputSchema: %{
          type: "object",
          properties: %{
            jwks_uri: %{type: "string", description: "https URL of the JWKS document"},
            client_id: %{
              type: "string",
              description: "client_id for keys from this URL: 1-200 of A-Z a-z 0-9 . _ @ : / -"
            },
            scopes: scopes_schema(),
            revoke_missing: %{
              type: "boolean",
              description: "Revoke a key when it disappears from the URL; default false"
            }
          },
          required: ["jwks_uri", "client_id", "scopes"]
        }
      }
    ]
  end

  defp scopes_schema do
    %{
      type: "array",
      items: %{type: "string", enum: @scopes},
      minItems: 1,
      description: "Non-empty subset of #{Enum.join(@scopes, ", ")}"
    }
  end

  @doc "Run one propose tool; the result is MCP tool content."
  def call("client_key_propose", args) do
    with {:ok, client_id} <- client_id(args),
         {:ok, scopes} <- scopes(args),
         {:ok, jwk} <- public_jwk(Map.get(args, "jwk")) do
      proposal =
        Jason.OrderedObject.new([
          {"v", 1},
          {"kind", "client_key"},
          {"client_id", client_id},
          {"scopes", scopes},
          {"jwk", jwk}
        ])

      respond(proposal, "Register key")
    else
      {:refused, message} -> refusal(message)
    end
  end

  def call("client_key_source_propose", args) do
    with {:ok, uri} <- jwks_uri(Map.get(args, "jwks_uri")),
         {:ok, client_id} <- client_id(args),
         {:ok, scopes} <- scopes(args),
         {:ok, revoke_missing} <- revoke_missing(Map.get(args, "revoke_missing", false)) do
      proposal =
        Jason.OrderedObject.new([
          {"v", 1},
          {"kind", "jwks_source"},
          {"jwks_uri", uri},
          {"client_id", client_id},
          {"scopes", scopes},
          {"revoke_missing", revoke_missing}
        ])

      respond(proposal, "Add source")
    else
      {:refused, message} -> refusal(message)
    end
  end

  @doc "The `propose` query value for a proposal; the format the dashboard parses."
  def encode(proposal), do: proposal |> Jason.encode!() |> Base.url_encode64(padding: false)

  defp respond(proposal, action) do
    param = encode(proposal)

    if byte_size(param) > @max_param do
      refusal("the proposal is longer than the dashboard accepts; shorten the client_id or URL")
    else
      url = dashboard_url() <> "/dashboard/client-keys?propose=" <> param

      text =
        Jason.encode!(%{
          "proposed" => true,
          "registered" => false,
          "dashboard_url" => url,
          "owner_instruction" =>
            "Open this link signed in as the workspace owner, check the filled-in form, " <>
              "and click #{action}. Nothing is registered until you do.",
          "proposal" => proposal
        })

      {:ok, %{content: [%{type: "text", text: text}]}}
    end
  end

  defp dashboard_url do
    case System.get_env("ALLSOURCE_DASHBOARD_URL") do
      url when is_binary(url) and url != "" -> String.trim_trailing(url, "/")
      _ -> @default_dashboard
    end
  end

  defp client_id(args) do
    case Map.get(args, "client_id") do
      id when is_binary(id) and byte_size(id) in 1..200 ->
        if id =~ ~r/\A[A-Za-z0-9._@:\/-]+\z/,
          do: {:ok, id},
          else: refuse("client_id may use only A-Z a-z 0-9 . _ @ : / -")

      _ ->
        refuse("client_id is required: 1-200 of A-Z a-z 0-9 . _ @ : / -")
    end
  end

  defp scopes(args) do
    case Map.get(args, "scopes") do
      [_ | _] = requested ->
        case Enum.reject(requested, &(&1 in @scopes)) do
          [] ->
            {:ok, Enum.filter(@scopes, &(&1 in requested))}

          unknown ->
            refuse(
              "unsupported scopes #{inspect(unknown)}; choose from #{Enum.join(@scopes, ", ")}"
            )
        end

      _ ->
        refuse("scopes must be a non-empty subset of #{Enum.join(@scopes, ", ")}")
    end
  end

  defp public_jwk(%{} = jwk) do
    case Enum.filter(@private_members, &Map.has_key?(jwk, &1)) do
      [] ->
        with "EC" <- jwk["kty"],
             "P-256" <- jwk["crv"],
             true <- coordinate?(jwk["x"]) and coordinate?(jwk["y"]) do
          {:ok,
           Jason.OrderedObject.new([
             {"kty", "EC"},
             {"crv", "P-256"},
             {"x", jwk["x"]},
             {"y", jwk["y"]}
           ])}
        else
          _ ->
            refuse("jwk must be a public P-256 key: kty EC, crv P-256, x and y 32 bytes base64url")
        end

      secret ->
        refuse(
          "jwk carries private key material (#{Enum.join(secret, ", ")}). Nothing was proposed. " <>
            "Send only kty, crv, x and y. Treat this private key as exposed: generate a new " <>
            "keypair where the service runs and never paste the private key into a chat or tool."
        )
    end
  end

  defp public_jwk(_), do: refuse("jwk is required: a public P-256 JWK object")

  defp coordinate?(value), do: is_binary(value) and value =~ ~r/\A[A-Za-z0-9_-]{43}\z/

  defp jwks_uri(uri) when is_binary(uri) and byte_size(uri) <= 2048 do
    case URI.parse(uri) do
      %URI{scheme: "https", host: host, userinfo: nil} when is_binary(host) and host != "" ->
        {:ok, uri}

      _ ->
        refuse("jwks_uri must be an https URL with a host name and no user info")
    end
  end

  defp jwks_uri(_), do: refuse("jwks_uri is required: an https URL")

  defp revoke_missing(value) when is_boolean(value), do: {:ok, value}
  defp revoke_missing(_), do: refuse("revoke_missing must be true or false")

  defp refuse(message), do: {:refused, message}

  defp refusal(message),
    do: {:ok, %{content: [%{type: "text", text: "refused: " <> message}], isError: true}}
end
