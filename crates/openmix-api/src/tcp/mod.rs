//! Line-delimited compatibility control.
mod activators;
pub mod protocol;

use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::broadcast,
    task::JoinSet,
};

use crate::{
    ApiError,
    auth::{TcpAuthOutcome, TcpAuthSession},
    http::query::extract_function_params,
    outbound::{self, Outbound, OutboundReader, WRITE_TIMEOUT},
    server::ServerState,
    shortcuts::TriggerSource,
    xml::xpath::{XPathError, evaluate_xpath},
};
use protocol::{
    MAX_TCP_LINE_BYTES, SubscriptionTopic, TcpCommand, TcpParseError, TcpResponse, parse_tcp_line,
};

pub(crate) async fn listen(listener: TcpListener, state: Arc<ServerState>) -> io::Result<()> {
    let mut clients = JoinSet::new();
    let result = loop {
        tokio::select! {
            biased;
            () = state.shutdown.cancelled() => break Ok(()),
            _ = clients.join_next(), if !clients.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let Some(client) = state.admit(false) else { continue; };
                    let state = state.clone();
                    clients.spawn(async move {
                        let _client = client;
                        let _ = connection(stream, &state).await;
                    });
                }
                Err(error) => break Err(error),
            }
        }
    };
    state.shutdown.cancel();
    if tokio::time::timeout(Duration::from_millis(1800), async {
        while clients.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        clients.shutdown().await;
    }
    result
}

async fn write(writer: &mut (impl AsyncWriteExt + Unpin), line: &str) -> io::Result<()> {
    tokio::time::timeout(WRITE_TIMEOUT, writer.write_all(line.as_bytes())).await?
}

async fn next_line(
    reader: &mut (impl AsyncBufReadExt + Unpin),
    line: &mut Vec<u8>,
) -> io::Result<()> {
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            return Ok(());
        }
        let end = buf.iter().position(|byte| *byte == b'\n');
        let len = end
            .map_or(buf.len(), |i| i + 1)
            .min(MAX_TCP_LINE_BYTES + 1 - line.len());
        line.extend_from_slice(&buf[..len]);
        reader.consume(len);
        if end.is_some_and(|i| i < len) || line.len() > MAX_TCP_LINE_BYTES {
            return Ok(());
        }
    }
}

#[derive(Clone)]
enum TcpFrame {
    Reply(String),
    Tally(String),
}

#[derive(Default)]
struct Feeds {
    tally: Option<String>,
    acts: Option<activators::Activators>,
}

impl Feeds {
    async fn refresh(
        &mut self,
        outbound: &Outbound<TcpFrame>,
        state: &ServerState,
    ) -> io::Result<()> {
        let snapshot = state.dispatcher().sink().snapshot();
        if let Some(last) = &mut self.tally {
            let current = snapshot.tally_string();
            if *last != current {
                outbound.update(Some(TcpFrame::Tally(current.clone())));
                *last = current;
            }
        }
        if let Some(last) = &mut self.acts {
            let current = activators::snapshot(&snapshot);
            for (key, value) in &current {
                if last.get(key).is_some_and(|old| old != value)
                    || (!last.contains_key(key) && value != "0" && value != "0.0000")
                {
                    queue(outbound, activators::line(key, value).to_wire(), state).await?;
                }
            }
            for (key, old) in last.iter() {
                if !current.contains_key(key) && old != "0" && old != "0.0000" {
                    let zero = if key.0.ends_with("Volume") {
                        "0.0000"
                    } else {
                        "0"
                    };
                    queue(outbound, activators::line(key, zero).to_wire(), state).await?;
                }
            }
            *last = current;
        }
        Ok(())
    }
}

async fn queue(outbound: &Outbound<TcpFrame>, wire: String, state: &ServerState) -> io::Result<()> {
    if outbound.send(TcpFrame::Reply(wire), &state.shutdown).await || state.shutdown.is_cancelled()
    {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "TCP outbound queue stalled",
        ))
    }
}

async fn connection(mut stream: TcpStream, state: &ServerState) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let (reader, writer) = stream.split();
    let (outbound, queued) = outbound::channel(128);
    tokio::try_join!(
        produce(BufReader::new(reader), outbound, state),
        transmit(writer, queued, state)
    )?;
    Ok(())
}

async fn transmit(
    mut writer: impl AsyncWriteExt + Unpin,
    mut queued: OutboundReader<TcpFrame>,
    state: &ServerState,
) -> io::Result<()> {
    let mut last_tally = None;
    loop {
        let next = tokio::select! {
            biased;
            () = state.shutdown.cancelled() => {
                let _ = tokio::time::timeout(Duration::from_millis(100), write(&mut writer, &TcpResponse::QuitOk.to_wire())).await;
                break;
            }
            next = queued.recv() => next,
        };
        let Some(line) = next else {
            break;
        };
        let wire = match line {
            TcpFrame::Tally(tally) => {
                if last_tally.as_ref() == Some(&tally) {
                    continue;
                }
                last_tally = Some(tally.clone());
                TcpResponse::TallyOk(tally).to_wire()
            }
            TcpFrame::Reply(line) => {
                if let Some(tally) = line.strip_prefix("SUBSCRIBE OK TALLY\r\nTALLY OK ") {
                    last_tally = Some(tally.trim_end_matches("\r\n").to_owned());
                }
                line
            }
        };
        tokio::select! {
            biased;
            result = write(&mut writer, &wire) => result?,
            () = state.shutdown.cancelled() => return Ok(()),
        }
    }
    writer.shutdown().await
}

async fn produce(
    mut reader: impl AsyncBufReadExt + Unpin,
    outbound: Outbound<TcpFrame>,
    state: &ServerState,
) -> io::Result<()> {
    let mut auth = TcpAuthSession::new(&state.config.auth.mode);
    let mut feeds = Feeds::default();
    let mut events = state.dispatcher().sink().subscribe_events();
    let mut line = Vec::new();
    queue(&outbound, TcpResponse::VersionOk.to_wire(), state).await?;
    loop {
        tokio::select! {
            biased;
            () = state.shutdown.cancelled() => break,
            event = events.recv(), if feeds.tally.is_some() || feeds.acts.is_some() => {
                if matches!(event, Err(broadcast::error::RecvError::Closed)) { break; }
                feeds.refresh(&outbound, state).await?;
            }
            result = next_line(&mut reader, &mut line) => {
                result?;
                if line.is_empty() { break; }
                let command = parse_tcp_line(&line);
                line.clear();
                if matches!(command, Ok(Some(TcpCommand::Subscribe(SubscriptionTopic::Tally) | TcpCommand::Unsubscribe(SubscriptionTopic::Tally) | TcpCommand::Auth { .. }))) {
                    outbound.update(None);
                }
                let (reply, done) = tokio::select! {
                    () = state.shutdown.cancelled() => break,
                    response = respond(command, &mut auth, &mut feeds, state) => response,
                };
                if let Some(reply) = reply { queue(&outbound, reply, state).await?; }
                if done { break; }
            }
        }
    }
    Ok(())
}

async fn respond(
    parsed: Result<Option<TcpCommand>, TcpParseError>,
    auth: &mut TcpAuthSession<'_>,
    feeds: &mut Feeds,
    state: &ServerState,
) -> (Option<String>, bool) {
    let command = match parsed {
        Ok(Some(command)) => command,
        Ok(None) => return (None, false),
        Err(TcpParseError::LineTooLong) => {
            return (
                Some(ApiError::PayloadTooLarge.to_tcp_error_line(None)),
                true,
            );
        }
        Err(error) if auth.authenticated() => return (Some(error.to_response().to_wire()), false),
        Err(_) => return (Some(ApiError::Unauthorized.to_tcp_error_line(None)), false),
    };
    let response = match command {
        TcpCommand::Quit => return (Some(TcpResponse::QuitOk.to_wire()), true),
        TcpCommand::Auth { credential } => match auth.authenticate(&credential) {
            TcpAuthOutcome::Authenticated => TcpResponse::AuthOk,
            TcpAuthOutcome::Failed { disconnect } => {
                *feeds = Feeds::default();
                return (
                    Some(ApiError::Unauthorized.to_tcp_error_line(Some("AUTH"))),
                    disconnect,
                );
            }
        },
        _ if !auth.authenticated() => {
            return (Some(ApiError::Unauthorized.to_tcp_error_line(None)), false);
        }
        TcpCommand::Version => TcpResponse::VersionOk,
        TcpCommand::Function { name, mut params } => {
            params.merge([("Function", name)].into_iter().collect());
            let result = async {
                let params = extract_function_params(&params)?;
                let command_tag = if params.extra.is_empty() {
                    params.function.clone()
                } else {
                    params.extra.clone()
                };
                state
                    .shortcuts
                    .execute_function(&params, TriggerSource::Tcp { command_tag })
                    .await
            }
            .await;
            if let Err(error) = result {
                return (Some(error.to_tcp_error_line(Some("FUNCTION"))), false);
            }
            TcpResponse::FunctionOk
        }
        TcpCommand::Xml => match state.xml() {
            Ok(xml) => TcpResponse::XmlPayload(xml),
            Err(error) => return (Some(error.to_tcp_error_line(Some("XML"))), false),
        },
        TcpCommand::XmlText { xpath } => xmltext(state, &xpath),
        TcpCommand::Tally => {
            TcpResponse::TallyOk(state.dispatcher().sink().snapshot().tally_string())
        }
        TcpCommand::Subscribe(topic) => {
            let snapshot = state.dispatcher().sink().snapshot();
            if topic == SubscriptionTopic::Tally {
                let current = snapshot.tally_string();
                feeds.tally = Some(current.clone());
                return (
                    Some(
                        TcpResponse::SubscribeOk(topic).to_wire()
                            + &TcpResponse::TallyOk(current).to_wire(),
                    ),
                    false,
                );
            }
            feeds.acts = Some(activators::snapshot(&snapshot));
            TcpResponse::SubscribeOk(topic)
        }
        TcpCommand::Unsubscribe(topic) => {
            match topic {
                SubscriptionTopic::Tally => feeds.tally = None,
                SubscriptionTopic::Acts => feeds.acts = None,
            }
            TcpResponse::UnsubscribeOk(topic)
        }
        TcpCommand::Acts { name, input_slot } => {
            let snapshot = state.dispatcher().sink().snapshot();
            activators::snapshot(&snapshot)
                .iter()
                .find(|((key, slot), _)| key.eq_ignore_ascii_case(&name) && *slot == input_slot)
                .map_or_else(
                    || TcpResponse::CommandError {
                        verb: "ACTS",
                        reason: "Unknown activator or invalid input slot".into(),
                    },
                    |(key, value)| activators::line(key, value),
                )
        }
    };
    (Some(response.to_wire()), false)
}

fn xmltext(state: &ServerState, xpath: &str) -> TcpResponse {
    match state.xml() {
        Ok(xml) => match evaluate_xpath(&xml, xpath, &state.config.xml_root_mode) {
            Ok(text) => TcpResponse::XmlTextOk(text),
            Err(error) => TcpResponse::CommandError {
                verb: "XMLTEXT",
                reason: match error {
                    XPathError::InvalidXPath(_) => "Invalid XPath",
                    XPathError::PathNotFound => "Path not found",
                }
                .into(),
            },
        },
        Err(error) => TcpResponse::CommandError {
            verb: "XMLTEXT",
            reason: error.to_string(),
        },
    }
}
