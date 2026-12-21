//! What people record on a request besides moving it: the developer's test
//! checklist on the preview and regression checks, and the regression queue
//! (the mock engine's `saveVerification`, `updateRegression` and
//! `regressionQueue`). Each checks the request (`404`), the person's role
//! (`403`), then the status (`409`), as the mock API does.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use serde_json::{Value, json};
use sqlx::Row;

use super::commands;
use super::errors;
use super::handlers::{parse_id, present};
use super::lifecycle::Status;
use super::transitions::{is_responsible_developer, load, normalize_checks};
use crate::auth::{self, CurrentUser};
use crate::error::ApiError;
use crate::lang::Lang;
use crate::roles::{Permission, Role};
use crate::state::AppState;

/// `PUT /requests/{id}/verification`: a responsible developer saves the test
/// of each criterion on the preview while the request is in code review.
/// Nothing else changes; `approveWork` sends the final results.
pub async fn save_verification(
    State(state): State<AppState>,
    lang: Lang,
    current: CurrentUser,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let id = parse_id(&id).ok_or_else(|| ApiError::bad_path_param(lang, "id"))?;
    let checks = commands::verification_draft(&bytes, lang)?;
    let user = &current.user;
    let mut tx = state.db(lang)?.begin().await.map_err(ApiError::db(lang))?;
    let (mut request, owners) = load(&mut tx, id, user, lang).await?;
    if !is_responsible_developer(user, &request, &owners) {
        return Err(errors::developer_only_test(lang));
    }
    if request.status != Status::CodeReview {
        return Err(errors::not_testing(lang));
    }
    let verification = normalize_checks(&request, &checks);
    request.details.insert("verification".into(), verification);
    request.save(&mut tx).await.map_err(ApiError::db(lang))?;
    tx.commit().await.map_err(ApiError::db(lang))?;
    Ok(Json(present(&state, user, &request, lang).await?))
}

/// `PUT /requests/{id}/regression`: a responsible developer records regression
/// results. Unknown check ids are ignored; a closed request is `409`.
pub async fn update_regression(
    State(state): State<AppState>,
    lang: Lang,
    current: CurrentUser,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let id = parse_id(&id).ok_or_else(|| ApiError::bad_path_param(lang, "id"))?;
    let results = commands::regression_update(&bytes, lang)?;
    let user = &current.user;
    let mut tx = state.db(lang)?.begin().await.map_err(ApiError::db(lang))?;
    let (mut request, owners) = load(&mut tx, id, user, lang).await?;
    if !is_responsible_developer(user, &request, &owners) {
        return Err(errors::developer_only_regression(lang));
    }
    if request.status.is_terminal() {
        return Err(errors::request_closed(lang));
    }
    if let Some(checks) = request.details.get_mut("regression").and_then(Value::as_array_mut) {
        for check in checks {
            // The last result sent for a check counts.
            if let Some((_, result)) = results.iter().rev().find(|(cid, _)| check["id"].as_str() == Some(cid)) {
                check["result"] = json!(result);
            }
        }
    }
    request.save(&mut tx).await.map_err(ApiError::db(lang))?;
    tx.commit().await.map_err(ApiError::db(lang))?;
    Ok(Json(present(&state, user, &request, lang).await?))
}

/// `GET /regression-checks` (`regression:view`): open requests with regression
/// checks that the person is responsible for (every one for an admin).
pub async fn regression_queue(
    State(state): State<AppState>,
    lang: Lang,
    current: CurrentUser,
) -> Result<Json<Vec<Value>>, ApiError> {
    let user = &current.user;
    auth::require(user, Permission::RegressionView, lang)?;
    let db = state.db(lang)?;
    let rows = sqlx::query(
        "select r.id, r.title, r.project_id, r.status, r.details->'regression' as checks
           from requests r
          where jsonb_array_length(coalesce(r.details->'regression', '[]')) > 0
            and r.status not in ('done', 'rejected', 'cancelled')
            and ($1 or r.assignee_id = $2
                 or exists (select 1 from project_owners o where o.project_id = r.project_id and o.user_id = $2))
          order by r.id",
    )
    .bind(user.role == Role::Admin)
    .bind(user.id)
    .fetch_all(db)
    .await
    .map_err(ApiError::db(lang))?;
    let queue = rows
        .iter()
        .map(|row| -> Result<Value, sqlx::Error> {
            Ok(json!({
                "requestId": row.try_get::<i64, _>("id")?,
                "title": row.try_get::<String, _>("title")?,
                "projectId": row.try_get::<uuid::Uuid, _>("project_id")?,
                "status": row.try_get::<String, _>("status")?,
                "checks": row.try_get::<Value, _>("checks")?,
            }))
        })
        .collect::<Result<_, _>>()
        .map_err(ApiError::db(lang))?;
    Ok(Json(queue))
}
