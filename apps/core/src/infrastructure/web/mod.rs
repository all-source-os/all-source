// Web layer - HTTP handlers, WebSocket, and API routes
// Clean Architecture: Infrastructure Layer

pub mod api;
pub mod api_v1;
mod archive_work;
pub mod audit_api;
pub mod auth_api;
pub mod boot_gate;
pub mod conditional;
pub mod config_api;
pub mod demo_api;
pub mod event_history;
pub mod handlers;
#[cfg(all(feature = "heap-profile", target_os = "linux"))]
pub mod heap_profile_api;
pub mod http_metrics;
#[cfg(feature = "prime")]
pub mod prime_api;
pub mod read_cost;
pub mod read_model_api;
pub mod response_limit;
mod retained_query;
pub mod search_api;
pub mod signing_api;
#[cfg(feature = "multi-tenant")]
pub mod tenant_api;
pub mod tenant_egress_api;
#[cfg(feature = "multi-tenant")]
pub mod tenant_query_usage_api;
pub mod view_api;
pub mod websocket;

// Public API re-exports
pub use api::serve;
pub use websocket::{EventFilters, WebSocketConfig, WebSocketManager, WebSocketStats};

// Handler state re-exports for convenience
pub use handlers::{
    ArticleHandlerState, CreatorHandlerState, ForkHandlerState, PaymentHandlerState,
};
