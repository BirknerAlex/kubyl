//! Traffic numbers on nodes. Filled in by the controller adapters (see `stats/`).

/// What a controller's metrics say about one node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RouteStats {
    /// Requests per second.
    pub rps: f64,
    /// Requests per second by status class: 1xx..5xx at index 0..4.
    pub classes: [f64; 5],
    /// Share of 5xx among all requests, 0 to 1.
    pub error_rate: f64,
    /// Seconds.
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
    /// Bytes per second.
    pub bytes_in: Option<f64>,
    pub bytes_out: Option<f64>,
    pub scope: Scope,
}

/// What a controller can attribute the numbers to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    /// The route (or Ingress) itself.
    #[default]
    Route,
    /// Only the backend Service: the numbers are the Service's, whichever route they came by.
    Service,
}
