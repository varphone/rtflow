use super::*;

pub(super) fn audit_handler(state: Arc<AdminState>) -> Handler {
    Arc::new(move |req, writer: ResponseWriter<_>| {
        let state = state.clone();
        Box::pin(async move {
            if authorize(&state, &req).await.is_none() {
                return unauthorized(writer).await;
            }
            let Some(control) = state.config.control.as_ref() else {
                return respond_json(
                    writer,
                    404,
                    &error_body("control_disabled", "控制面不可用"),
                    None,
                )
                .await;
            };
            let limit = req
                .query
                .get("limit")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(25)
                .clamp(1, 1000);
            let offset = req
                .query
                .get("offset")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            let text = req.query.get("q").map(String::as_str);
            let kind = req.query.get("kind").map(String::as_str);
            let category = req.query.get("type").map(String::as_str);
            let value = control.audit_query(limit, offset, text, kind, category);
            respond_json(writer, 200, &value, None).await
        })
    })
}
