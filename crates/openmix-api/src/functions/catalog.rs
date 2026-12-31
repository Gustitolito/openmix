use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Transition,
    Overlay,
    Audio,
    Playback,
    Replay,
    Ptz,
    Browser,
    Visual,
    Title,
    DataSource,
    Output,
    Dynamic,
    Preset,
    Automation,
}

#[derive(Debug, Clone, Serialize)]
pub struct FunctionDefinition {
    pub name: &'static str,
    pub category: Category,
    #[serde(serialize_with = "serialize_parameters")]
    pub parameters: &'static [&'static str],
}

#[must_use]
pub fn function_catalog() -> &'static [FunctionDefinition] {
    &CATALOG
}

pub(super) fn find(name: &str) -> Option<&'static FunctionDefinition> {
    CATALOG
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(name))
}

macro_rules! catalog {
    ($( $category:ident [$($parameter:ident),*] $($name:ident)+ ; )+) => {
        [$(catalog!(@rows $category [$($parameter),*] $($name)+)),+].concat()
    };
    (@rows $category:ident $parameters:tt $($name:ident)+) => {
        &[$(catalog!(@row $category $parameters $name)),+] as &[FunctionDefinition]
    };
    (@row $category:ident [$($parameter:ident),*] $name:ident) => {
        FunctionDefinition { name: stringify!($name), category: Category::$category, parameters: &[$(stringify!($parameter)),*] }
    };
}

static CATALOG: std::sync::LazyLock<Vec<FunctionDefinition>> = std::sync::LazyLock::new(|| {
    catalog! {
        Transition [Input,Mix] Cut CutDirect QuickPlay Transition1 Transition2 Transition3 Transition4;
        Transition [Input,Duration,Mix] Fade Zoom Wipe Slide Fly CrossZoom FlyRotate Cube CubeZoom VerticalWipe VerticalSlide Merge WipeReverse SlideReverse Stinger1 Stinger2 Stinger3 Stinger4 Stinger5 Stinger6 Stinger7 Stinger8;
        Transition [Value] SetTransitionEffect1 SetTransitionEffect2 SetTransitionEffect3 SetTransitionEffect4 SetTransitionDuration1 SetTransitionDuration2 SetTransitionDuration3 SetTransitionDuration4;
        Transition [Value,Mix] SetFader;
        Transition [Duration,Mix] FadeToBlack;
        Transition [Mix] ReverseTransition CancelTransition;
        Overlay [Input] OverlayInput1 OverlayInput2 OverlayInput3 OverlayInput4 OverlayInput5 OverlayInput6 OverlayInput7 OverlayInput8 OverlayInput1In OverlayInput2In OverlayInput3In OverlayInput4In OverlayInput5In OverlayInput6In OverlayInput7In OverlayInput8In PreviewOverlayInput1 PreviewOverlayInput2 PreviewOverlayInput3 PreviewOverlayInput4 PreviewOverlayInput5 PreviewOverlayInput6 PreviewOverlayInput7 PreviewOverlayInput8;
        Overlay [] OverlayInput1Out OverlayInput2Out OverlayInput3Out OverlayInput4Out OverlayInput5Out OverlayInput6Out OverlayInput7Out OverlayInput8Out OverlayInput1Off OverlayInput2Off OverlayInput3Off OverlayInput4Off OverlayInput5Off OverlayInput6Off OverlayInput7Off OverlayInput8Off OverlayInput1Zoom OverlayInput2Zoom OverlayInput3Zoom OverlayInput4Zoom OverlayInput5Zoom OverlayInput6Zoom OverlayInput7Zoom OverlayInput8Zoom OverlayInput1Last OverlayInput2Last OverlayInput3Last OverlayInput4Last OverlayInput5Last OverlayInput6Last OverlayInput7Last OverlayInput8Last;
        Overlay [Value] OverlayInputAllOff;
        Audio [Input,Bus,Value] ApplyAudioDspPreset;
        Audio [Value] SetDuckingEnabled;
        Audio [] ToggleDucking ResetLoudness;
        Audio [Input] Audio AudioOn AudioOff AudioAuto AudioAutoOn AudioAutoOff Solo SoloOn SoloOff;
        Audio [Input,Value] SetVolume SetVolumeFade SetBalance SetGain AudioBus AudioBusOn AudioBusOff SetAudioDelay;
        Audio [Value] SetMasterVolume SetBusAVolume SetBusBVolume SetBusCVolume SetBusDVolume SetBusEVolume SetBusFVolume SetBusGVolume SetHeadphonesVolume BusXAudio BusXAudioOn BusXAudioOff BusXSendToMaster BusXSendToMasterOn BusXSendToMasterOff BusXSolo BusXSoloOn BusXSoloOff;
        Audio [] MasterAudio MasterAudioOn MasterAudioOff BusAAudio BusAAudioOn BusAAudioOff BusBAudio BusBAudioOn BusBAudioOff BusCAudio BusCAudioOn BusCAudioOff BusDAudio BusDAudioOn BusDAudioOff BusEAudio BusEAudioOn BusEAudioOff BusFAudio BusFAudioOn BusFAudioOff BusGAudio BusGAudioOn BusGAudioOff;
        Playback [Input,Mix] PreviewInput ActiveInput;
        Playback [Mix] PreviewInputNext PreviewInputPrevious;
        Playback [Input] NextCue PreviousCue Play Pause PlayPause Restart LoopOn LoopOff MarkIn MarkOut MarkReset MarkResetIn MarkResetOut AutoPlayOn AutoPlayOff AutoPauseOn AutoPauseOff AutoRestartOn AutoRestartOff RemoveInput NextItem PreviousItem CreateVirtualInput ResetInput;
        Playback [Input,Value] JumpToCue SetPosition SetRate MoveInput SetInputName SelectIndex;
        Playback [Value] AddInput;
        Replay [] ReplayStartRecording ReplayStopRecording ReplayToggleRecording ReplayMarkIn ReplayMarkOut ReplayMarkCancel ReplayPlay ReplayPause ReplayPlayPause ReplayStop ReplayPlayLastEvent ReplayPlayLastEventToOutput ReplayPlayAllEvents ReplayPlayAllEventsToOutput ReplayLive ReplayTransitionToAir ReplayReturnToLive;
        Replay [Value] ReplayMarkInOut ReplayPlayEventByIndex ReplayPlayEventByIndexToOutput ReplaySetSpeed ReplayChangeSpeed ReplaySelectCamera ReplayJumpFrames ReplayJumpSeconds ReplaySelectBank ReplaySelectChannel;
        Visual [Input,Value] SetLayer SetMultiViewOverlay MoveLayer MoveMultiViewOverlay LayerOnOff MultiViewOverlay LayerOn MultiViewOverlayOn LayerOff MultiViewOverlayOff SetZoom SetPanX SetPanY SetCCLiftRGB SetCCLiftR SetCCLiftG SetCCLiftB SetCCGammaRGB SetCCGammaR SetCCGammaG SetCCGammaB SetCCGainRGB SetCCGainR SetCCGainG SetCCGainB SetCCSaturation SetCCHue;
        Visual [Input,Value,SelectedIndex] SetAlpha;
        Visual [Input] ColourCorrectionReset;
        Title [Input,Value,SelectedName,SelectedIndex] SetText SetImage SetColor SetTextColour;
        Title [Input,SelectedName,SelectedIndex] SetTextVisible SetTextVisibleOn SetTextVisibleOff SetImageVisible SetImageVisibleOn SetImageVisibleOff;
        Title [Input] PauseRender ResumeRender TitlePlayIntro TitlePlayOutro;
        DataSource [Value] DataSourceNextRow DataSourcePreviousRow DataSourceSelectRow DataSourceRefresh;
        Ptz [Input,Value] PTZMoveUp PTZMoveDown PTZMoveLeft PTZMoveRight PTZMoveUpLeft PTZMoveUpRight PTZMoveDownLeft PTZMoveDownRight PTZZoomIn PTZZoomOut PTZFocusNear PTZFocusFar PTZRecallPreset PTZSavePreset;
        Ptz [Input] PTZStop PTZZoomStop PTZFocusAuto PTZHome;
        Browser [Input] BrowserReload;
        Browser [Input,Value] BrowserNavigate;
        Output [] StartVirtualCamera StopVirtualCamera ToggleVirtualCamera;
        Output [] StartRecording StopRecording StartStopRecording StartExternal StopExternal StartStopExternal StartIsoRecord StopIsoRecord StartStopIsoRecord StartMultiCorder StopMultiCorder StartStopMultiCorder Fullscreen FullscreenOn FullscreenOff Fullscreen2 Fullscreen2On Fullscreen2Off NextPlayListEntry PreviousPlayListEntry;
        Output [Value,Channel] StartStreaming StopStreaming StartStopStreaming;
        Output [Value] SetMultiviewLayout SetDualCanvasEnabled SetDualCanvasSafeArea;
        Output [] ToggleDualCanvas ToggleCaptions ClearCaptions;
        Output [Value] SetCaptionsEnabled;
        Output [Value,SelectedName] PushCaptionText;
        Output [Input] SetDualCanvasProgram;
        Output [Input,Value] SetOutputFullscreen SetOutputFullscreen2 SnapshotInput;
        Output [Value] StartPlayList StopPlayList SelectPlayList Snapshot;
        Dynamic [Value] SetDynamicInput1 SetDynamicInput2 SetDynamicInput3 SetDynamicInput4 SetDynamicValue1 SetDynamicValue2 SetDynamicValue3 SetDynamicValue4;
        Preset [Value] OpenPreset SavePreset;
        Preset [] ResetStudio UndoConfig RedoConfig;
        Replay [Channel] ReplayToggleQuadView;
        Replay [Channel,Value] ReplaySetQuadView;
        Automation [] ClearPendingTriggers RundownGo RundownHold RundownHoldOn RundownHoldOff RundownAutoAdvance RundownAutoAdvanceOn RundownAutoAdvanceOff RundownStop;
        Automation [Value] RundownSkip RundownSelectNext SetAutoSwitchEnabled;
        Automation [] ToggleAutoSwitch ResumeAutoSwitch;
        Automation [Value] RunMacro StopMacro;
        Automation [] StopAllMacros;
    }
});

#[derive(Serialize)]
struct ParameterSchema {
    name: &'static str,
    #[serde(rename = "type")]
    value_type: &'static str,
    default: serde_json::Value,
    description: &'static str,
}

fn serialize_parameters<S: serde::Serializer>(
    params: &[&'static str],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde_json::json;
    let schemas: Vec<_> = params
        .iter()
        .map(|&name| {
            let (value_type, default, description) = match name {
                "Bus" => ("string", json!(""), "Master, M or A..G instead of Input"),
                "Input" => (
                    "string",
                    json!(""),
                    "Input UUID, 1-based slot, title, preview (0), program (-1), or Dynamic1..4",
                ),
                "Value" => (
                    "string",
                    json!(""),
                    "Function-specific payload. Dynamic1..4 substitute stored values",
                ),
                "Duration" => ("integer", json!(0), "Duration in milliseconds, 0..=30000"),
                "SelectedName" => ("string", json!(""), "Title field name"),
                "SelectedIndex" => (
                    "integer",
                    json!(-1),
                    "Field or layer index, as specified by the function",
                ),
                "Mix" => (
                    "string",
                    json!("0"),
                    "Mix 0..=3 or comma-separated mix indices",
                ),
                "Channel" => ("string", json!(""), "Optional 1-based channel"),
                _ => unreachable!("catalog parameter"),
            };
            ParameterSchema {
                name,
                value_type,
                default,
                description,
            }
        })
        .collect();
    schemas.serialize(serializer)
}
