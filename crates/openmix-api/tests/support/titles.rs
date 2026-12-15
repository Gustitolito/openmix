use super::*;
use openmix_core::{DataSourceHealth, DataSourceId, TitlePlaybackPhase};

async fn request(server: &ApiServerHandle, method: &str, path: &str, body: Value) -> Http {
    http(
        server.http_addr,
        method,
        &format!("/api/v1/{path}"),
        &format!("{CONTROLLER_BEARER_HEADER}Content-Type: application/json\r\n"),
        &body.to_string(),
    )
    .await
}

async fn ok(server: &ApiServerHandle, method: &str, path: &str, body: Value) -> Value {
    let response = request(server, method, path, body).await;
    assert_eq!(response.status(), 200, "{method} {path} {}", response.body);
    response.json()
}

async fn create_feed(fixture: &Fixture, server: &ApiServerHandle) -> DataSourceId {
    let result = ok(server, "POST", "data-sources", json!({
        "name":"Scores", "enabled":true, "kind":{"kind":"http_json","url":"http://localhost/live?secret=private-query",
        "headers":{"Authorization":"Bearer private-header", "X-Api-Key":"private-key", "Accept":"application/json"}}
    })).await;
    let id = serde_json::from_value(result["id"].clone()).unwrap();
    fixture
        .apply(C::ReportDataSourceStatus {
            id,
            health: DataSourceHealth::Active,
            row_count: 5,
            last_updated_ms: Some(123),
            preview_fields: [("score".into(), "4".into())].into(),
        })
        .await;
    id
}

#[tokio::test]
async fn title_and_feed_routes_require_authorization() {
    let fixture = Fixture::new(controller_bearer_config(), 256).await;
    let server = fixture.start().await;
    for (method, path) in [
        ("GET", "titles/templates"),
        ("POST", "titles/2/animation"),
        ("GET", "data-sources"),
        ("POST", "data-sources"),
        ("DELETE", "data-sources/id"),
        ("POST", "data-sources/id/row"),
        ("POST", "data-sources/id/refresh"),
        ("POST", "data-bindings"),
        ("DELETE", "data-bindings"),
    ] {
        let response = http(server.http_addr, method, &format!("/api/v1/{path}"), "", "").await;
        assert_eq!(response.status(), 401, "{method} {path}");
    }
    fixture.finish(server).await;
}

#[tokio::test]
async fn malformed_source_ids_return_json_errors() {
    let fixture = Fixture::new(controller_bearer_config(), 256).await;
    let server = fixture.start().await;
    for (method, suffix) in [("DELETE", ""), ("POST", "/refresh"), ("POST", "/row")] {
        let path = format!("data-sources/bad-id{suffix}");
        let response = request(&server, method, &path, json!({"row":0})).await;
        assert_eq!(response.status(), 400);
        assert_eq!(
            response.json(),
            json!({
                "ok":false, "code":"InvalidParameter", "message":"invalid parameter 'id': expected a UUID",
                "error":{"code":"InvalidParameter","message":"invalid parameter 'id': expected a UUID","field":"id"}
            })
        );
    }
    fixture.finish(server).await;
}

#[tokio::test]
async fn templates_and_title_transport() {
    let fixture = Fixture::new(controller_bearer_config(), 256).await;
    let server = fixture.start().await;
    let templates = ok(&server, "GET", "titles/templates", Value::Null).await;
    assert_eq!(templates.as_array().unwrap().len(), 6);
    assert_eq!(
        templates,
        json!(openmix_core::title::BUILTIN_TITLE_TEMPLATE_CATALOG)
    );
    let uuid = fixture.ids[1].to_string();
    for (input, action, phase) in [
        ("2", "intro", TitlePlaybackPhase::Intro),
        ("Title", "outro", TitlePlaybackPhase::Outro),
        (uuid.as_str(), "hide", TitlePlaybackPhase::Hidden),
        ("title", "hold", TitlePlaybackPhase::Hold),
    ] {
        ok(
            &server,
            "POST",
            &format!("titles/{input}/animation"),
            json!({"action":action}),
        )
        .await;
        assert_eq!(
            fixture.sink.snapshot().inputs[1].title_config.desired_phase,
            phase
        );
    }
    for action in ["pause", "resume"] {
        ok(
            &server,
            "POST",
            "titles/2/animation",
            json!({"action":action}),
        )
        .await;
        assert_eq!(
            fixture.sink.snapshot().inputs[1]
                .title_config
                .animation
                .render_paused,
            action == "pause"
        );
    }
    assert_eq!(
        request(
            &server,
            "POST",
            "titles/2/animation",
            json!({"action":"invalid"})
        )
        .await
        .status(),
        400
    );
    fixture.finish(server).await;
}

#[tokio::test]
async fn source_crud_redaction_row_refresh_and_binding_cascade() {
    let fixture = Fixture::new(controller_bearer_config(), 256).await;
    let server = fixture.start().await;
    let id = create_feed(&fixture, &server).await;
    let path = format!("data-sources/{id}");
    let target = json!({"input_id":fixture.ids[1],"field_name":"headline","target_kind":"Text"});
    let mut binding = target.clone();
    binding["source_id"] = json!(id);
    binding["selector"] = json!("score");
    ok(&server, "POST", "data-bindings", binding.clone()).await;
    let listing = ok(&server, "GET", "data-sources", Value::Null).await;
    assert_eq!(listing["bindings"][0]["selector"], "score");
    let source = &listing["sources"][0];
    assert_eq!(source["health"], "Active");
    assert_eq!(source["row_count"], 5);
    assert_eq!(source["preview_fields"]["score"], "4");
    assert_eq!(source["kind"]["headers"]["Authorization"], "[REDACTED]");
    assert_eq!(source["kind"]["headers"]["X-Api-Key"], "[REDACTED]");
    assert_eq!(source["kind"]["headers"]["Accept"], "application/json");
    assert!(!listing.to_string().contains("private-"));
    assert!(
        !ok(&server, "GET", "state", Value::Null)
            .await
            .to_string()
            .contains("private-")
    );
    ok(&server, "POST", "data-sources", source.clone()).await;
    assert_eq!(fixture.sink.snapshot().data_sources.len(), 1);
    assert_eq!(fixture.sink.snapshot().data_sources[0].row_count, 5);
    for (body, expected) in [
        (json!({"row":2}), 2),
        (json!({"delta":1}), 3),
        (json!({"delta":-1}), 2),
    ] {
        ok(&server, "POST", &format!("{path}/row"), body).await;
        assert_eq!(
            fixture.sink.snapshot().data_sources[0].selected_row,
            expected
        );
    }
    for body in [
        json!({"row":1,"delta":1}),
        json!({"delta":0}),
        json!({"delta":2}),
    ] {
        assert_eq!(
            request(&server, "POST", &format!("{path}/row"), body)
                .await
                .status(),
            400
        );
    }
    ok(&server, "POST", &format!("{path}/refresh"), Value::Null).await;
    assert_eq!(fixture.sink.snapshot().data_sources[0].refresh_seq, 1);
    ok(&server, "DELETE", "data-bindings", target).await;
    assert_eq!(fixture.sink.snapshot().data_bindings, []);
    ok(&server, "POST", "data-bindings", binding).await;
    ok(&server, "DELETE", &path, Value::Null).await;
    assert_eq!(fixture.sink.snapshot().data_bindings, []);
    assert_eq!(fixture.sink.snapshot().data_sources, []);
    fixture.finish(server).await;
}

#[tokio::test]
async fn named_title_and_feed_functions() {
    let fixture = Fixture::new(controller_bearer_config(), 256).await;
    let server = fixture.start().await;
    let id = create_feed(&fixture, &server).await;
    for (prefix, field) in [("SetTextVisible", "headline"), ("SetImageVisible", "logo")] {
        for (suffix, hidden) in [("", true), ("On", false), ("Off", true), ("", false)] {
            ok(&server,"POST","command",json!({"kind":"function","function":format!("{prefix}{suffix}"),"Input":"2","SelectedName":field})).await;
            assert_eq!(
                fixture.sink.snapshot().inputs[1]
                    .dynamic_fields
                    .hidden_fields
                    .contains(field),
                hidden
            );
        }
    }
    for name in [
        "PauseRender",
        "ResumeRender",
        "TitlePlayIntro",
        "TitlePlayOutro",
    ] {
        ok(
            &server,
            "POST",
            "command",
            json!({"kind":"function","function":name,"Input":"Title"}),
        )
        .await;
        let config = &fixture.sink.snapshot().inputs[1].title_config;
        match name {
            "PauseRender" => assert!(config.animation.render_paused),
            "ResumeRender" => assert!(!config.animation.render_paused),
            "TitlePlayIntro" => assert_eq!(config.desired_phase, TitlePlaybackPhase::Intro),
            _ => assert_eq!(config.desired_phase, TitlePlaybackPhase::Outro),
        }
    }
    for (name, value, expected) in [
        ("DataSourceSelectRow", "sCoReS,2".to_owned(), 2),
        ("DataSourceNextRow", id.to_string(), 3),
        ("DataSourcePreviousRow", "Scores".into(), 2),
        ("DataSourceRefresh", "scores".into(), 2),
    ] {
        ok(
            &server,
            "POST",
            "command",
            json!({"kind":"function","function":name,"Value":value}),
        )
        .await;
        assert_eq!(
            fixture.sink.snapshot().data_sources[0].selected_row,
            expected
        );
    }
    assert_eq!(fixture.sink.snapshot().data_sources[0].refresh_seq, 1);
    fixture.finish(server).await;
}
