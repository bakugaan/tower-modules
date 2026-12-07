//! Backend of the starter experiment, nested under `/api/m/modlab/x/starter` (registered in `src/backends.rs`).
//! `GET /ping` → `{slug, now, net}` · `GET /count` → `{count}` (the counter main.js keeps in the KV store).

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use tower_core::module::web::ApiError;

pub fn routes(ctx: crate::Ctx) -> Router {
    Router::new().route("/ping", get(ping)).route("/count", get(count)).with_state(ctx)
}

async fn ping(State(ctx): State<crate::Ctx>) -> Json<Value> {
    // `net` shows the outside-world switch: TW_MODLAB_STARTER_NET=on (off unless set, containment rule 4)
    Json(json!({"slug": ctx.slug, "now": tower_core::now(), "net": ctx.flag("NET")}))
}

async fn count(State(ctx): State<crate::Ctx>) -> Result<Json<Value>, ApiError> {
    let kv = ctx.kv.clone();
    let v = crate::blocking(move || kv.get("count")).await?;
    Ok(Json(json!({"count": v.unwrap_or(json!(0))})))
}
