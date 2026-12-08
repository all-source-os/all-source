import Config

history_clients =
  case Jason.decode(System.get_env("ALLSOURCE_EVENT_HISTORY_CLIENTS", "{}")) do
    {:ok, clients} when is_map(clients) -> clients
    _ -> %{}
  end

config :query_service_ex,
  event_history_enabled: System.get_env("ALLSOURCE_EVENT_HISTORY_ENABLED") == "true",
  event_history_origin: System.get_env("ALLSOURCE_EVENT_HISTORY_WEB_ORIGIN"),
  event_history_clients: history_clients

# Customer review remains opt-in until connection consent and release gates pass.
config :query_service_ex,
  customer_review_enabled: System.get_env("CUSTOMER_REVIEW_ENABLED") == "true",
  customer_evidence_enabled: System.get_env("CUSTOMER_EVIDENCE_ENABLED") == "true",
  customer_replay_enabled: System.get_env("CUSTOMER_REPLAY_ENABLED") == "true",
  customer_connections_enabled: System.get_env("CUSTOMER_CONNECTIONS_ENABLED") == "true",
  customer_remote_enabled: System.get_env("CUSTOMER_REMOTE_ENABLED") == "true",
  views_fold_enabled: System.get_env("VIEWS_FOLD_ENABLED") == "true",
  customer_oauth_issuer: System.get_env("CUSTOMER_OAUTH_ISSUER"),
  customer_review_resource: System.get_env("CUSTOMER_REVIEW_RESOURCE")

# Runtime configuration for production
# All environment variables are optional at startup - the app will fail gracefully
# when trying to use unconfigured services.
if config_env() == :prod do
  # Edition: "community" (default) or "enterprise"
  edition = System.get_env("ALLSOURCE_EDITION", "community")
  config :query_service_ex, :edition, String.to_atom(edition)

  key_authority_mode =
    case System.get_env("ALLSOURCE_KEY_AUTHORITY_MODE", "")
         |> String.trim()
         |> String.downcase() do
      "" ->
        :shadow

      "shadow" ->
        :shadow

      "off" ->
        :off

      "enforce" ->
        :enforce

      raw ->
        raise "ALLSOURCE_KEY_AUTHORITY_MODE must be off, shadow or enforce, got #{inspect(raw)}"
    end

  config :query_service_ex, :key_authority_mode, key_authority_mode

  legacy_key_sunset =
    case System.get_env("ALLSOURCE_LEGACY_KEY_SUNSET", "") |> String.trim() do
      "" ->
        nil

      raw ->
        case DateTime.from_iso8601(raw) do
          {:ok, at, _offset} ->
            at

          _ ->
            raise "ALLSOURCE_LEGACY_KEY_SUNSET must be an RFC3339 instant, got #{inspect(raw)}"
        end
    end

  config :query_service_ex, :legacy_key_sunset, legacy_key_sunset

  # Secret key base - use provided value or generate a temporary one for health checks
  secret_key_base =
    System.get_env("SECRET_KEY_BASE") ||
      Base.encode64(:crypto.strong_rand_bytes(64))

  host = System.get_env("PHX_HOST") || "localhost"
  port = String.to_integer(System.get_env("PORT") || "3902")

  # Allowed origins for both WebSocket (check_origin) and HTTP (CORSPlug).
  # The frontend at www.all-source.xyz connects cross-origin to the QS.
  allowed_origins =
    case System.get_env("ALLOWED_ORIGINS") do
      nil -> ["https://www.all-source.xyz", "https://all-source.xyz"]
      origins -> origins |> String.split(",", trim: true) |> Enum.map(&String.trim/1)
    end

  config :query_service_ex, cors_origins: allowed_origins

  config :query_service_ex, QueryServiceExWeb.Endpoint,
    url: [host: host, port: 443, scheme: "https"],
    http: [
      # Enable IPv6 and bind on all interfaces.
      ip: {0, 0, 0, 0, 0, 0, 0, 0},
      port: port
    ],
    secret_key_base: secret_key_base,
    check_origin: allowed_origins

  # Configure Rust Core backend URLs and authentication
  #
  # For leader-follower replication:
  #   CORE_WRITE_URL  — URL of the leader node (writes always go here)
  #   CORE_READ_URLS  — comma-separated list of all node URLs for round-robin reads
  #
  # Backwards compatible: if neither is set, CORE_URL is used for both reads and writes.
  core_url = System.get_env("CORE_URL") || "http://localhost:3900"

  core_write_url = System.get_env("CORE_WRITE_URL") || core_url

  core_read_urls =
    case System.get_env("CORE_READ_URLS") do
      nil -> [core_url]
      "" -> [core_url]
      urls -> urls |> String.split(",", trim: true) |> Enum.map(&String.trim/1)
    end

  core_max_replication_lag_ms =
    String.to_integer(System.get_env("CORE_MAX_REPLICATION_LAG_MS") || "5000")

  core_health_check_interval_ms =
    String.to_integer(System.get_env("CORE_HEALTH_CHECK_INTERVAL_MS") || "5000")

  config :query_service_ex,
    core_url: core_url,
    core_write_url: core_write_url,
    core_read_urls: core_read_urls,
    core_ws_url: System.get_env("CORE_WS_URL") || "ws://localhost:3900/api/v1/events/stream",
    core_ws_enabled: System.get_env("CORE_WS_ENABLED", "true") == "true",
    core_api_key: System.get_env("CORE_API_KEY"),
    views_core_api_key: System.get_env("VIEWS_CORE_API_KEY"),
    core_max_replication_lag_ms: core_max_replication_lag_ms,
    core_health_check_interval_ms: core_health_check_interval_ms
end
