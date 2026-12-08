use crate::{http::query::*, tcp::protocol::*, *};
use axum::http::StatusCode;
use serde_json::json;

#[test]
fn error_contracts() {
    for (error, status, code) in [
        (ApiError::MissingFunction, 400, "InvalidParameter"),
        (
            ApiError::InvalidParameter {
                param: "Input",
                detail: "bad".into(),
            },
            400,
            "InvalidParameter",
        ),
        (
            ApiError::RangeOrValidation {
                param: "crop",
                detail: "bad".into(),
            },
            422,
            "InvalidParameter",
        ),
        (ApiError::Unauthorized, 401, "Unauthorized"),
        (ApiError::ForbiddenPath("path".into()), 403, "ForbiddenPath"),
        (
            ApiError::UnknownFunction("x".into()),
            404,
            "UnknownFunction",
        ),
        (ApiError::InputNotFound("x".into()), 404, "InputNotFound"),
        (ApiError::DynamicInputEmpty(2), 404, "DynamicInputEmpty"),
        (ApiError::EmptyPreview, 409, "EmptyPreview"),
        (ApiError::EmptyProgram, 409, "EmptyProgram"),
        (ApiError::PayloadTooLarge, 413, "PayloadTooLarge"),
        (ApiError::Unsupported("x".into()), 501, "Unsupported"),
        (ApiDispatchError::Closed.into(), 503, "ServiceUnavailable"),
        (
            ApiDispatchError::QueueFull.into(),
            503,
            "ServiceUnavailable",
        ),
        (ApiDispatchError::Timeout.into(), 503, "ServiceUnavailable"),
        (
            ApiDispatchError::CoreRejected {
                code: "TransitionInProgress",
                status_strict: StatusCode::CONFLICT,
                message: "busy".into(),
            }
            .into(),
            409,
            "TransitionInProgress",
        ),
        (ApiError::Io("oops".into()), 500, "InternalError"),
    ] {
        assert_eq!(
            error.http_status(HttpErrorMode::StrictSemantic).as_u16(),
            status
        );
        assert_eq!(
            error.http_status(HttpErrorMode::Legacy500).as_u16(),
            if matches!(status, 401 | 413) {
                status
            } else {
                500
            }
        );
        assert_eq!(
            serde_json::to_value(error.to_json_payload()).unwrap(),
            json!({"ok":false,"code":code,"message":error.to_string()})
        );
    }
    assert_eq!(
        ApiError::Unauthorized.to_tcp_error_line(None),
        "ER Authentication required\r\n"
    );
    assert_eq!(
        ApiError::Io("x\r\ny".into()).to_tcp_error_line(Some("XML\r")),
        "XML ER i/o error: xy\r\n"
    );
}
#[test]
fn query_overrides_body_after_case_folding() {
    let mut body = CaseInsensitiveParams::from_json(
        &json!({"FUNCTION":"Fade","Duration":500,"SelectedIndex":-1,"Extra":true}),
    )
    .unwrap();
    body.merge(CaseInsensitiveParams::from_query(
        "fUNCTion=SetText&SelectedName=A+B&Value=X%26Y&INPUT=2&format=json",
    ));
    assert_eq!(
        extract_function_params(&body).unwrap(),
        FunctionParams {
            function: "SetText".into(),
            input: "2".into(),
            value: "X&Y".into(),
            duration: Some(500),
            selected_name: "A B".into(),
            selected_index: Some(-1),
            mix: "0".into(),
            channel: String::new(),
            extra: "true".into(),
            format: Some("json".into())
        }
    );
    assert_eq!(
        extract_function_params(&CaseInsensitiveParams::from_query("Function=+")),
        Err(ApiError::MissingFunction)
    );
    for q in [
        "Duration=30001",
        "Duration=-1",
        "Duration=",
        "SelectedIndex=x",
        "SelectedIndex=2147483648",
    ] {
        assert!(
            extract_function_params(&CaseInsensitiveParams::from_query(&format!(
                "Function=Fade&{q}"
            )))
            .is_err()
        );
    }
    for v in [json!([]), json!({"Function":{}})] {
        assert!(CaseInsensitiveParams::from_json(&v).is_err());
    }
}
#[test]
fn typed_controls() {
    assert_eq!(parse_mix_indices("0, 1,3").unwrap(), [0, 1, 3]);
    for raw in ["", "4", "0,", "0,x"] {
        assert!(parse_mix_indices(raw).is_err());
    }
    let volume = |s| parse_relative_or_abs_f32(s, 50.0, 0.0, 100.0, "Value");
    for (s, v) in [("50", 50.0), ("+=60", 100.0), ("-=5", 45.0)] {
        assert!((volume(s).unwrap() - v).abs() < f32::EPSILON);
    }
    for s in ["NaN", "inf", "+=foo", "-=inf"] {
        assert!(volume(s).is_err());
    }
    assert_eq!(parse_volume_fade_value("120,0").unwrap(), (100.0, 1));
    assert_eq!(parse_volume_fade_value("-5,70000").unwrap(), (0.0, 60000));
    for raw in ["2", "NaN,20", "1,x", "1,2,3"] {
        assert!(parse_volume_fade_value(raw).is_err());
    }
    assert_eq!(parse_hex_rgba("#ff0011").unwrap(), [255, 0, 17, 255]);
    assert_eq!(parse_hex_rgba("#00aaBB55").unwrap(), [0, 170, 187, 85]);
    for raw in ["xyz", "#gg0011", "#+10011", "ééé"] {
        assert!(parse_hex_rgba(raw).is_err());
    }
    let values = ["a", "b", "c", "d"].map(str::to_owned);
    assert_eq!(substitute_dynamic_value("dYNAMic3", &values, false), "c");
    assert_eq!(
        substitute_dynamic_value("Dynamic4", &values, true),
        "Dynamic4"
    );
    assert_eq!(
        substitute_dynamic_value("Dynamic5", &values, false),
        "Dynamic5"
    );
}

#[test]
fn command_lines_and_failures() {
    assert_eq!(parse_tcp_line(b"\r\n"), Ok(None));
    assert_eq!(parse_tcp_line(b"vErSion\n"), Ok(Some(TcpCommand::Version)));
    assert_eq!(parse_tcp_line(b"xml\r\n"), Ok(Some(TcpCommand::Xml)));
    assert_eq!(
        parse_tcp_line(&vec![b'x'; MAX_TCP_LINE_BYTES + 1]),
        Err(TcpParseError::LineTooLong)
    );
    assert!(matches!(
        parse_tcp_line(&[255]),
        Err(TcpParseError::InvalidLine)
    ));
    assert!(parse_tcp_line(b"QUIT\nXML\n").is_err());
    let TcpCommand::Function { name, params } =
        parse_tcp_command("fuNction SetText vAlue=A%26B+C").unwrap()
    else {
        panic!()
    };
    assert_eq!(name, "SetText");
    assert_eq!(params.get("VALUE"), Some("A&B C"));
    assert_eq!(
        parse_tcp_command("XMLTEXT  /openmix/active "),
        Ok(TcpCommand::XmlText {
            xpath: "/openmix/active".into()
        })
    );
    assert_eq!(
        parse_tcp_command("auth user:two words \r\n"),
        Ok(TcpCommand::Auth {
            credential: "user:two words ".into()
        })
    );
    assert_eq!(
        parse_tcp_command("acts InputAudio 2"),
        Ok(TcpCommand::Acts {
            name: "InputAudio".into(),
            input_slot: Some(2)
        })
    );
    assert_eq!(
        parse_tcp_command("acts Recording"),
        Ok(TcpCommand::Acts {
            name: "Recording".into(),
            input_slot: None
        })
    );
    assert_eq!(
        parse_tcp_command("subscribe acts"),
        Ok(TcpCommand::Subscribe(SubscriptionTopic::Acts))
    );
    assert_eq!(
        parse_tcp_command("unsubscribe tally"),
        Ok(TcpCommand::Unsubscribe(SubscriptionTopic::Tally))
    );
    assert_eq!(parse_tcp_command("quit"), Ok(TcpCommand::Quit));
    assert_eq!(parse_tcp_command("tally"), Ok(TcpCommand::Tally));
    for (line, verb) in [
        ("function", "FUNCTION"),
        ("acts a 0", "ACTS"),
        ("acts a 1 b", "ACTS"),
        ("acts", "ACTS"),
        ("subscribe x", "SUBSCRIBE"),
        ("unsubscribe", "UNSUBSCRIBE"),
        ("xmltext", "XMLTEXT"),
        ("auth", "AUTH"),
    ] {
        assert!(
            matches!(parse_tcp_command(line),Err(TcpParseError::MalformedArguments{verb:v,..}) if v==verb)
        );
    }
    assert_eq!(
        parse_tcp_command("nope")
            .unwrap_err()
            .to_response()
            .to_wire(),
        "ER Unknown command\r\n"
    );
}

#[test]
fn exact_response_bytes() {
    for (r, wire) in [
        (TcpResponse::VersionOk, "VERSION OK OpenMix 0.1.0\r\n"),
        (TcpResponse::FunctionOk, "FUNCTION OK Completed\r\n"),
        (
            TcpResponse::XmlPayload("<x>é</x>".into()),
            "XML 9\r\n<x>é</x>",
        ),
        (
            TcpResponse::XmlTextOk("a\rb\nc".into()),
            "XMLTEXT OK abc\r\n",
        ),
        (TcpResponse::TallyOk("01".into()), "TALLY OK 01\r\n"),
        (TcpResponse::AuthOk, "AUTH OK\r\n"),
        (TcpResponse::QuitOk, "QUIT OK\r\n"),
        (
            TcpResponse::SubscribeOk(SubscriptionTopic::Acts),
            "SUBSCRIBE OK ACTS\r\n",
        ),
        (
            TcpResponse::UnsubscribeOk(SubscriptionTopic::Tally),
            "UNSUBSCRIBE OK TALLY\r\n",
        ),
        (
            TcpResponse::ActsOk {
                name: "A\n".into(),
                input_slot: Some(1),
                value: "B\r".into(),
            },
            "ACTS OK A 1 B\r\n",
        ),
        (
            TcpResponse::ActsOk {
                name: "Recording".into(),
                input_slot: None,
                value: "1".into(),
            },
            "ACTS OK Recording 1\r\n",
        ),
        (
            TcpResponse::CommandError {
                verb: "AUTH",
                reason: "bad\ncredentials".into(),
            },
            "AUTH ER badcredentials\r\n",
        ),
        (
            TcpResponse::GeneralError("Line too long".into()),
            "ER Line too long\r\n",
        ),
    ] {
        assert_eq!(r.to_wire(), wire);
    }
}
