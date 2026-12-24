//! Web UI API for spending (see crate::spending): Settings → Spending.

use super::*;
use crate::spending::{self, Limit};

pub fn routes() -> axum::Router<Shared> {
    axum::Router::new()
        .route("/api/spending", get(month))
        .route("/api/spending/limit", get(limit).put(put_limit))
}

#[derive(Deserialize)]
struct MonthQuery {
    /// Such as "2026-12"; empty means this month.
    #[serde(default)]
    month: String,
}

async fn month(State(st): State<Shared>, Query(q): Query<MonthQuery>) -> Response {
    let dir = spending::dir();
    let month = if q.month.is_empty() { spending::this_month() } else { q.month };
    if !spending::valid_month(&month) {
        return err(StatusCode::BAD_REQUEST, "month must look like 2026-12");
    }
    let sums = spending::month(&dir, &month);
    // Models that would be counted from now on, whatever happened to the calls so far.
    let router = st.router();
    let priced: Vec<&String> = sums.models.keys().filter(|m| climb::cost(&router, m, &[]).is_some()).collect();
    Json(json!({"month": month, "today": chrono::Local::now().format("%Y-%m-%d").to_string(), "months": spending::months(&dir),
                "total": sums.total, "models": sums.models, "days": sums.days, "priced": priced}))
    .into_response()
}

/// The limit and what was spent this month; null without a limit.
async fn limit() -> Response {
    match spending::status(&spending::dir()) {
        Ok(s) => Json(s).into_response(),
        Err(e) => err(StatusCode::CONFLICT, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
struct LimitBody {
    /// null takes the limit away.
    dollars: Option<f64>,
    #[serde(default)]
    stop: bool,
}

async fn put_limit(Json(b): Json<LimitBody>) -> Response {
    if b.dollars.is_some_and(|d| !(0.0..=1e9).contains(&d) || d == 0.0) {
        return err(StatusCode::BAD_REQUEST, "the limit must be a number of dollars above 0");
    }
    match spending::set_limit(&spending::dir(), b.dollars.map(|dollars| Limit { dollars, stop: b.stop })) {
        Ok(()) => limit().await,
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}
