//! Source controls and a read-only view of the selected payload.
use crate::{
    ActiveModal, FileDialogKind, StudioApp,
    i18n::{format as translate, tr},
    palette::{BG_ELEVATED, METER_GREEN, STATUS_WARN, TEXT_MUTED, mono},
};
use egui::{Button, DragValue, Label, Sense, TextEdit, Ui, vec2};
use openmix_core::{
    CoreCommand, CoreError, DataSourceHealth, DataSourceId, DataSourceKind as Kind,
    DataSourcePreset, DataSourceRecord, StudioSnapshot,
};
use openmix_i18n::Message;
use std::{fmt, mem::discriminant, path::Path};

use super::add::combo;

const REDACTED: &str = "[REDACTED]";

#[derive(Debug, Default)]
pub(crate) struct DataDraft {
    selected: Option<DataSourceId>,
    form: SourceForm,
}

struct SourceForm {
    editing: bool,
    source: DataSourcePreset,
    headers: Vec<(String, String)>,
    request: Option<u64>,
    error: Option<FormError>,
}

enum FormError {
    Message(Message),
    Validation(CoreError),
}

// Never format the editable header buffers, including newly entered credentials.
impl fmt::Debug for SourceForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SourceForm")
            .field("id", &self.source.id)
            .finish_non_exhaustive()
    }
}

impl Default for SourceForm {
    fn default() -> Self {
        Self {
            editing: false,
            source: DataSourcePreset {
                id: DataSourceId::new(),
                name: String::new(),
                enabled: true,
                selected_row: 0,
                kind: Kind::JsonFile {
                    path: String::new(),
                    poll_interval_ms: 500,
                },
            },
            headers: Vec::new(),
            request: None,
            error: None,
        }
    }
}

impl DataDraft {
    pub(crate) fn accept_file(&mut self, request: u64, path: &Path) {
        if self.form.request != Some(request) {
            return;
        }
        match &mut self.form.source.kind {
            Kind::JsonFile { path: file, .. } => *file = path.to_string_lossy().into_owned(),
            Kind::CsvFile {
                path: file,
                delimiter,
                ..
            } => {
                *file = path.to_string_lossy().into_owned();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tsv"))
                {
                    *delimiter = '\t';
                }
            }
            _ => {}
        }
    }
}

impl StudioApp {
    pub(super) fn data_sources(&mut self, ui: &mut Ui, snapshot: &StudioSnapshot) {
        let mut draft = self.data.take().unwrap_or_default();
        let sources = &snapshot.data_sources;
        if let Some(editor) = &self.title_editor
            && snapshot.input_by_id(editor.id).is_some()
            && ui.button(tr(Message::DlgBackToTitleEditor)).clicked()
        {
            self.state.open_modal = Some(ActiveModal::TitleEditor {
                input_id: editor.id,
            });
        }
        if sources.is_empty() {
            ui.weak(tr(Message::DlgNoDataSources));
        }
        if !sources.iter().any(|s| Some(s.id) == draft.selected) {
            draft.selected = sources.first().map(|s| s.id);
        }
        if draft.form.editing && !sources.iter().any(|s| s.id == draft.form.source.id) {
            draft.form = SourceForm::default();
        }
        egui::ScrollArea::vertical()
            .id_salt("sources")
            .max_height(210.0)
            .show(ui, |ui| {
                for source in sources {
                    ui.push_id(source.id, |ui| draft.row(ui, self, source));
                    ui.separator();
                }
            });
        draft.form.show(ui, self, sources, &mut draft.selected);
        if let Some(source) = sources.iter().find(|s| Some(s.id) == draft.selected) {
            inspector(ui, source);
        }
        self.data = Some(draft);
    }
}

fn kind_labels(kind: &Kind) -> (&'static str, &'static str) {
    match kind {
        Kind::JsonFile { .. } => ("JSON", tr(Message::DlgJsonFile)),
        Kind::CsvFile { .. } => ("CSV", tr(Message::DlgCsvFile)),
        Kind::HttpJson { .. } => ("HTTP", "HTTP JSON"),
        Kind::WebSocketJson { .. } => ("WS", "WebSocket JSON"),
    }
}

impl DataDraft {
    fn row(&mut self, ui: &mut Ui, app: &mut StudioApp, source: &DataSourceRecord) {
        let id = source.id;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.selected, Some(id), &source.name);
            ui.label(
                mono(kind_labels(&source.kind).0)
                    .small()
                    .background_color(BG_ELEVATED),
            );
            let (color, label) = match &source.health {
                DataSourceHealth::Active => (METER_GREEN, tr(Message::DlgStatusActive).to_owned()),
                DataSourceHealth::Idle => (TEXT_MUTED, tr(Message::DlgStatusIdle).to_owned()),
                DataSourceHealth::Error(error) => (
                    STATUS_WARN,
                    translate(Message::DlgErrorStatusDetail, &[("detail", error)]),
                ),
            };
            let (dot, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 3.0, color);
            ui.label(mono(label).small());
            let mut enabled = source.enabled;
            if ui.checkbox(&mut enabled, tr(Message::DlgEnabled)).changed() {
                let mut preset = DataSourcePreset::from(&source.redacted_for_api());
                preset.enabled = enabled;
                app.core(CoreCommand::UpsertDataSource { source: preset });
            }
        });
        ui.horizontal_wrapped(|ui| {
            let row = source.selected_row.saturating_add(1).min(source.row_count);
            if ui
                .add_enabled(row > 1, Button::new(tr(Message::Prev)))
                .clicked()
            {
                self.selected = Some(id);
                app.core(CoreCommand::StepDataSourceRow { id, delta: -1 });
            }
            ui.label(mono(translate(
                Message::DlgDataSourceRow,
                &[
                    ("row", &row.to_string()),
                    ("total", &source.row_count.to_string()),
                ],
            )));
            if ui
                .add_enabled(row < source.row_count, Button::new(tr(Message::Next)))
                .clicked()
            {
                self.selected = Some(id);
                app.core(CoreCommand::StepDataSourceRow { id, delta: 1 });
            }
            if ui.button(tr(Message::Refresh)).clicked() {
                self.selected = Some(id);
                app.core(CoreCommand::RequestDataSourceRefresh { id });
            }
            if ui.button(tr(Message::DlgEdit)).clicked() {
                self.selected = Some(id);
                self.form = SourceForm::edit(source);
            }
            if ui.button(tr(Message::DlgDelete)).clicked()
                && app.core(CoreCommand::RemoveDataSource { id })
                && self.form.source.id == id
            {
                self.form = SourceForm::default();
            }
        });
    }
}

impl SourceForm {
    fn edit(record: &DataSourceRecord) -> Self {
        let source = DataSourcePreset::from(&record.redacted_for_api());
        let headers = match &source.kind {
            Kind::HttpJson { headers, .. } => headers.clone().into_iter().collect(),
            _ => Vec::new(),
        };
        Self {
            editing: true,
            source,
            headers,
            request: None,
            error: None,
        }
    }

    fn name_and_kind(&mut self, ui: &mut Ui) {
        ui.add_space(5.0);
        ui.strong(if self.editing {
            tr(Message::DlgEditSource)
        } else {
            tr(Message::DlgNewSource)
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.source.name)
                    .hint_text(tr(Message::DlgSourceName))
                    .desired_width(190.0),
            );
            let active = kind_labels(&self.source.kind).1;
            combo(Message::DlgType)
                .selected_text(active)
                .show_ui(ui, |ui| {
                    for kind in [
                        Kind::JsonFile {
                            path: String::new(),
                            poll_interval_ms: 500,
                        },
                        Kind::CsvFile {
                            path: String::new(),
                            delimiter: ',',
                            has_header: true,
                            poll_interval_ms: 500,
                        },
                        Kind::HttpJson {
                            url: String::new(),
                            poll_interval_ms: 2000,
                            headers: std::collections::BTreeMap::new(),
                        },
                        Kind::WebSocketJson { url: String::new() },
                    ] {
                        let label = kind_labels(&kind).1;
                        let selected = discriminant(&self.source.kind) == discriminant(&kind);
                        if ui.selectable_label(selected, label).clicked() && !selected {
                            self.source.kind = kind;
                            self.headers.clear();
                            self.request = None;
                            self.error = None;
                        }
                    }
                });
        });
    }

    fn show(
        &mut self,
        ui: &mut Ui,
        app: &mut StudioApp,
        sources: &[DataSourceRecord],
        selected: &mut Option<DataSourceId>,
    ) {
        self.name_and_kind(ui);
        match &mut self.source.kind {
            Kind::JsonFile {
                path,
                poll_interval_ms,
            }
            | Kind::CsvFile {
                path,
                poll_interval_ms,
                ..
            } => {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        TextEdit::singleline(path)
                            .hint_text(tr(Message::DlgLocalFilePath))
                            .desired_width(300.0),
                    );
                    if ui.button(tr(Message::DlgBrowse)).clicked()
                        && let Some(request) =
                            app.start_dialog(FileDialogKind::SelectDataSourceFile)
                    {
                        self.request = Some(request);
                    }
                    poll(ui, poll_interval_ms, 100..=60_000);
                });
            }
            Kind::HttpJson {
                url,
                poll_interval_ms,
                ..
            } => {
                ui.horizontal_wrapped(|ui| {
                    url_edit(ui, url, "https://");
                    poll(ui, poll_interval_ms, 250..=300_000);
                });
                header_fields(ui, &mut self.headers);
            }
            Kind::WebSocketJson { url } => {
                url_edit(ui, url, tr(Message::DlgWebSocketUrlHint));
            }
        }
        if let Kind::CsvFile {
            delimiter,
            has_header,
            ..
        } = &mut self.source.kind
        {
            ui.horizontal_wrapped(|ui| {
                let label = |d: char| {
                    if d == '\t' {
                        "\\t".to_owned()
                    } else {
                        d.to_string()
                    }
                };
                combo(Message::DlgDelimiter)
                    .selected_text(label(*delimiter))
                    .show_ui(ui, |ui| {
                        for c in [',', ';', '\t', '|'] {
                            ui.selectable_value(delimiter, c, label(c));
                        }
                    });
                ui.checkbox(has_header, tr(Message::DlgHasHeaderRow));
            });
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(if self.editing {
                    tr(Message::DlgSaveChanges)
                } else {
                    tr(Message::DlgAddSource)
                })
                .clicked()
            {
                match self.build(sources) {
                    Ok(source) => {
                        let id = source.id;
                        if app.core(CoreCommand::UpsertDataSource { source }) {
                            *selected = Some(id);
                            *self = Self::default();
                        }
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            if self.editing && ui.button(tr(Message::Cancel)).clicked() {
                *self = Self::default();
            }
        });
        if let Some(error) = &self.error {
            let message = match error {
                FormError::Message(message) => tr(*message).to_owned(),
                FormError::Validation(error) => validation_message(error),
            };
            ui.colored_label(STATUS_WARN, message);
        }
    }

    fn build(&self, sources: &[DataSourceRecord]) -> Result<DataSourcePreset, FormError> {
        let mut source = self.source.clone();
        let previous = sources.iter().find(|s| s.id == source.id);
        if let Some(old) = previous {
            source.selected_row = old.selected_row;
            source.enabled = old.enabled;
        }
        if let Kind::HttpJson { url, headers, .. } = &mut source.kind {
            for (name, value) in &self.headers {
                if value == REDACTED
                    && !matches!(&self.source.kind,
                    Kind::HttpJson { headers: original, .. } if original.get(name).is_some_and(|v| v == REDACTED))
                {
                    return Err(FormError::Message(Message::DlgRenamedHeaderValue));
                }
            }
            if self.headers.iter().any(|(_, v)| v == REDACTED)
                && !previous.is_some_and(|s| matches!(s.redacted_for_api().kind, Kind::HttpJson { url: old, .. } if old == *url)) {
                return Err(FormError::Message(Message::DlgMaskedHeaderUrl));
            }
            headers.clear();
            for (name, value) in &self.headers {
                if headers.keys().any(|key| key.eq_ignore_ascii_case(name)) {
                    return Err(FormError::Message(Message::DlgUniqueHeaderNames));
                }
                headers.insert(name.clone(), value.clone());
            }
        }
        // Validate all other fields without replacing the URL that core will restore.
        let masked = matches!(&source.kind, Kind::HttpJson {url,..} | Kind::WebSocketJson {url} if url == REDACTED);
        if masked && let Some(old) = previous {
            let mut probe = source.clone();
            match (&mut probe.kind, &old.kind) {
                (Kind::HttpJson { url, .. }, Kind::HttpJson { .. }) => {
                    *url = "https://redacted.invalid".into();
                }
                (Kind::WebSocketJson { url }, Kind::WebSocketJson { .. }) => {
                    *url = "wss://redacted.invalid".into();
                }
                _ => return Err(FormError::Message(Message::DlgEnterNameAndUrl)),
            }
            probe.validate().map_err(FormError::Validation)?;
        } else {
            source.validate().map_err(FormError::Validation)?;
        }
        Ok(source)
    }
}

fn poll(ui: &mut Ui, ms: &mut u32, range: std::ops::RangeInclusive<u32>) {
    let label = ui.label(tr(Message::DlgPollInterval));
    ui.add(DragValue::new(ms).range(range).suffix(" ms"))
        .labelled_by(label.id);
}

fn url_edit(ui: &mut Ui, url: &mut String, hint: &str) {
    let secret = url.contains(['?', '@', '#']);
    ui.add(
        TextEdit::singleline(url)
            .desired_width(320.0)
            .hint_text(hint)
            .password(secret),
    );
}

fn header_fields(ui: &mut Ui, headers: &mut Vec<(String, String)>) {
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(Message::DlgRequestHeaders));
        if ui.button(tr(Message::DlgAddHeader)).clicked() {
            headers.push((String::new(), String::new()));
        }
    });
    let mut remove = None;
    for (i, (key, value)) in headers.iter_mut().enumerate() {
        ui.horizontal_wrapped(|ui| {
            ui.add(
                TextEdit::singleline(key)
                    .hint_text(tr(Message::DlgHeaderName))
                    .desired_width(160.0),
            );
            if value == REDACTED {
                ui.weak(REDACTED);
                if ui.button(tr(Message::DlgReplace)).clicked() {
                    value.clear();
                }
            } else {
                ui.add(
                    TextEdit::singleline(value)
                        .hint_text(tr(Message::DlgHeaderValue))
                        .password(true)
                        .desired_width(240.0),
                );
            }
            if ui.button(tr(Message::DlgRemove)).clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        headers.remove(i);
    }
}

fn inspector(ui: &mut Ui, source: &DataSourceRecord) {
    ui.separator();
    ui.strong(translate(
        Message::DlgParsedFieldsFor,
        &[("name", &source.name)],
    ));
    if source.preview_fields.is_empty() {
        ui.weak(tr(Message::DlgWaitingParsedFields));
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt(("preview", source.id))
        .max_height(210.0)
        .show(ui, |ui| {
            let column_width = (ui.available_width() / 3.0).min(255.0);
            egui::Grid::new("parsed fields")
                .striped(true)
                .max_col_width(column_width)
                .show(ui, |ui| {
                    for (key, value) in &source.preview_fields {
                        ui.add(Label::new(mono(key)).wrap());
                        ui.add(Label::new(value).wrap());
                        if ui.small_button(tr(Message::DlgCopySelector)).clicked() {
                            ui.ctx().copy_text(key.clone());
                        }
                        ui.end_row();
                    }
                });
        });
}

pub(super) fn validation_message(error: &CoreError) -> String {
    let CoreError::InvalidParameter { field, detail } = error else {
        return error.to_string();
    };
    let detail = match detail.as_str() {
        "must not be blank" => tr(Message::DlgParameterBlank).to_owned(),
        "expected a single ASCII column separator" => {
            tr(Message::DlgInvalidCsvDelimiter).to_owned()
        }
        "header names and values must not contain line breaks" => {
            tr(Message::DlgHeaderLineBreaks).to_owned()
        }
        "invalid or forbidden browser URL" => tr(Message::DlgInvalidBrowserUrl).to_owned(),
        "CSS exceeds 64 KiB" => tr(Message::DlgBrowserCssLimit).to_owned(),
        "expected http or https URL with host" => translate(
            Message::DlgDataSourceUrlSchemes,
            &[("first", "http"), ("second", "https")],
        ),
        "expected ws or wss URL with host" => translate(
            Message::DlgDataSourceUrlSchemes,
            &[("first", "ws"), ("second", "wss")],
        ),
        _ => detail
            .split_once(" is not in ")
            .and_then(|(value, range)| {
                let (min, max) = range.split_once("..=")?;
                Some(translate(
                    Message::DlgParameterRange,
                    &[("value", value), ("minimum", min), ("maximum", max)],
                ))
            })
            .unwrap_or_else(|| detail.clone()),
    };
    translate(
        Message::DlgInvalidParameter,
        &[("field", field), ("detail", &detail)],
    )
}
