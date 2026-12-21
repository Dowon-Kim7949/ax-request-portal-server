//! In-app notifications: stored as a message key with parameters, written out
//! in the reader's language when listed (the frontend mock's `notify`,
//! `notifyStatus` and `renderNotification`).

pub mod handlers;

use serde_json::{Map, Value, json};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::lang::Lang;
use crate::requests::lifecycle::Status;
use crate::requests::store::{StoredRequest, field};

/// Notifications kept per person; older ones go as new ones arrive.
pub const PER_USER_MAX: i64 = 200;

/// Stores a notification for each recipient (each once, in order), except the
/// person who caused it, and only for those whose settings take it: in-app on,
/// and, with "only what needs me", only notifications that ask for action.
///
/// # Errors
///
/// Database failures.
pub async fn notify(
    tx: &mut Transaction<'_, Postgres>,
    recipients: &[Uuid],
    key: &str,
    params: Value,
    request: Option<i64>,
    action_required: bool,
    except: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let mut done: Vec<Uuid> = Vec::new();
    for &user in recipients {
        if done.contains(&user) || Some(user) == except {
            continue;
        }
        done.push(user);
        let settings: Option<(bool, bool)> =
            sqlx::query_as("select in_app, only_action_required from notification_settings where user_id = $1")
                .bind(user)
                .fetch_optional(&mut **tx)
                .await?;
        let (in_app, only_action) = settings.unwrap_or((true, false));
        if !in_app || (only_action && !action_required) {
            continue;
        }
        sqlx::query("insert into notifications (user_id, request_id, key, params) values ($1, $2, $3, $4)")
            .bind(user)
            .bind(request)
            .bind(key)
            .bind(&params)
            .execute(&mut **tx)
            .await?;
        sqlx::query(
            "delete from notifications
              where user_id = $1
                and seq in (select seq from notifications where user_id = $1 order by seq desc offset $2)",
        )
        .bind(user)
        .bind(PER_USER_MAX)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// The notifications a request's new status sends (the mock's `notifyStatus`).
/// `event` is the one that led there; `actor` (if a person) is left out.
///
/// # Errors
///
/// Database failures.
pub async fn notify_status(
    tx: &mut Transaction<'_, Postgres>,
    request: &StoredRequest,
    owners: &[Uuid],
    event: &str,
    actor: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let devs = request.responsible(owners);
    let requester = [request.requester_id];
    let title = json!({ "title": request.title });
    let d = &request.details;
    let id = Some(request.id);
    let (to, key, params, action): (&[Uuid], &str, Value, bool) = match request.status {
        Status::ScopeCheck => (&requester, "scopeCheck", title, true),
        Status::Review => {
            let key = if event == "approveScope" { "scopeApproved" } else { "reportReady" };
            (&devs, key, title, true)
        }
        Status::InfoNeeded => {
            let questions = field(d, "infoRequest")["questions"]
                .as_array()
                .map(|q| q.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" / "));
            (&requester, "infoNeeded", json!({ "questions": questions.unwrap_or_else(|| request.title.clone()) }), true)
        }
        Status::Reporting if event == "provideInfo" => (&devs, "requesterAnswered", json!({}), false),
        Status::Rejected => {
            let reason = field(d, "rejectionReason").as_str().unwrap_or(&request.title);
            (&requester, "rejected", json!({ "reason": reason }), false)
        }
        Status::InProgress => (&requester, "workStarted", title, false),
        Status::CodeReview => (&devs, "workFinished", json!({}), true),
        Status::Verification => (&requester, "pleaseCheck", title, true),
        Status::ChangesRequested if event == "releaseFailed" => {
            // Why it was not merged: the note of the timeline's last entry.
            let reason = request.timeline.last().and_then(|e| e["note"].as_str()).unwrap_or(&request.title);
            (&devs, "releaseFailed", json!({ "reason": reason }), true)
        }
        Status::ChangesRequested => (&devs, "issueReported", title, true),
        Status::Done => {
            let mut everyone = vec![request.requester_id];
            everyone.extend(devs.iter().filter(|d| **d != request.requester_id));
            return notify(tx, &everyone, "released", title, id, false, actor).await;
        }
        Status::Cancelled => (&devs, "cancelled", title, false),
        // The merge runs on its own; the next notice is "live" or "it failed".
        Status::Submitted | Status::Reporting | Status::Releasing => return Ok(()),
    };
    notify(tx, to, key, params, id, action, actor).await
}

/// A notification as the contract's `Notification`, in `lang`.
pub fn render(
    lang: Lang,
    id: Uuid,
    request: Option<i64>,
    key: &str,
    params: &Map<String, Value>,
    created_at: &str,
    read_at: Option<&str>,
) -> Value {
    let (title, body) = text(lang, key, params);
    let mut n = Map::new();
    n.insert("id".into(), json!(id));
    if let Some(request) = request {
        n.insert("requestId".into(), json!(request));
    }
    let title = match request {
        Some(request) => format!("[#{request}] {title}"),
        None => title,
    };
    n.insert("title".into(), json!(title));
    n.insert("body".into(), json!(body));
    n.insert("createdAt".into(), json!(created_at));
    if let Some(read_at) = read_at {
        n.insert("readAt".into(), json!(read_at));
    }
    Value::Object(n)
}

/// `String(params[name])`: a string as is, anything else as JSON writes it.
fn param(params: &Map<String, Value>, name: &str) -> String {
    match params.get(name) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// The mock's `NOTIFICATIONS`, word for word: `(title, body)`.
fn text(lang: Lang, key: &str, params: &Map<String, Value>) -> (String, String) {
    let p = |name: &str| param(params, name);
    let ko = lang == Lang::Ko;
    let (title, body): (&str, String) = match key {
        "reportReady" => {
            (if ko { "구현 확인 보고서가 준비되었습니다" } else { "Feasibility report is ready" }, p("title"))
        }
        "scopeCheck" => (if ko { "진행 범위를 확인해 주세요" } else { "Please confirm the scope" }, p("title")),
        "scopeApproved" => (
            if ko { "요청자가 진행 범위를 확인했습니다" } else { "The requester confirmed the scope" },
            p("title"),
        ),
        "infoNeeded" => (if ko { "추가 정보가 필요합니다" } else { "More information needed" }, p("questions")),
        "requesterAnswered" => (
            if ko { "요청자가 답변했습니다" } else { "The requester answered" },
            (if ko { "보고서를 다시 쓰고 있습니다." } else { "The report is being rewritten." }).into(),
        ),
        "rejected" => (if ko { "진행하지 않기로 했습니다" } else { "This request will not go ahead" }, p("reason")),
        "workStarted" => (if ko { "작업을 시작했습니다" } else { "Work has started" }, p("title")),
        "workFinished" => (
            if ko { "AI 작업이 끝났습니다" } else { "AI work is done" },
            (if ko {
                "미리보기에서 완료 기준을 테스트해 주세요."
            } else {
                "Test the acceptance criteria on the preview."
            })
            .into(),
        ),
        "pleaseCheck" => (
            if ko { "결과를 확인해 주세요" } else { "Please check the result" },
            if ko {
                format!("{} \u{2014} 개발자가 테스트를 마쳤습니다. 확인하시면 바로 운영에 반영됩니다.", p("title"))
            } else {
                format!("{} \u{2014} the developer has tested it. Once you confirm, it goes live.", p("title"))
            },
        ),
        "issueReported" => {
            (if ko { "요청자가 문제를 알렸습니다" } else { "The requester reported a problem" }, p("title"))
        }
        "releaseFailed" => (if ko { "운영 반영에 실패했습니다" } else { "The release failed" }, p("reason")),
        "released" => (if ko { "운영에 반영되었습니다" } else { "It is live" }, p("title")),
        "cancelled" => (if ko { "요청이 취소되었습니다" } else { "Request cancelled" }, p("title")),
        other => (other, String::new()),
    };
    (title.to_owned(), body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_read_like_the_mock() {
        let params = |v: Value| v.as_object().unwrap().clone();
        let n = render(
            Lang::En,
            Uuid::nil(),
            Some(9),
            "pleaseCheck",
            &params(json!({ "title": "Search notices" })),
            "t",
            None,
        );
        assert_eq!(n["title"], "[#9] Please check the result");
        assert_eq!(n["body"], "Search notices \u{2014} the developer has tested it. Once you confirm, it goes live.");
        assert!(n.get("readAt").is_none());
        let n = render(
            Lang::Ko,
            Uuid::nil(),
            Some(9),
            "releaseFailed",
            &params(json!({ "reason": "충돌" })),
            "t",
            Some("r"),
        );
        assert_eq!(n["title"], "[#9] 운영 반영에 실패했습니다");
        assert_eq!(n["body"], "충돌");
        assert_eq!(n["readAt"], "r");
        let n = render(Lang::Ko, Uuid::nil(), None, "released", &params(json!({ "title": "검색" })), "t", None);
        assert_eq!(n["title"], "운영에 반영되었습니다");
    }
}
