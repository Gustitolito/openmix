/**
 * Companion API 2.x action definitions for OpenMix Studio.
 * All mutations dispatch over HTTP/JSON v1 (`POST /api/v1/command` or typed v1 routes).
 */

import {
	AUDIO_BUS_CHOICES,
	AUX_BUS_CHOICES,
	MIX_CHOICES,
	OVERLAY_CHANNEL_CHOICES,
	TRANSITION_EFFECTS,
} from './constants.js'

const HYPHENATED_UUID = '[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}'
const CUE_UUID = new RegExp(
	`^(?:[0-9a-f]{32}|(?:urn:uuid:)?${HYPHENATED_UUID}|\\{${HYPHENATED_UUID}\\})$`,
	'i',
)

function formatRelativeOrAbsolute(mode, amount) {
	const value = Number(amount)
	if (!Number.isFinite(value)) return '0'
	if (mode === 'increase') return `+=${Math.abs(value)}`
	if (mode === 'decrease') return `-=${Math.abs(value)}`
	return String(value)
}

export function getActionDefinitions(controller) {
	const state = controller.state
	const inputChoices = state.getInputChoices()
	const inputChoicesWithSpecial = state.getInputChoices({ includeSpecial: true })
	const optionalInputChoices = [{ id: '', label: '(Current Preview)' }, ...inputChoices]
	const dataSourceChoices = state.getDataSourceChoices()

	const runFn = (fnName, params = {}, opts = {}) =>
		controller.dispatchAction(fnName, () => controller.http.executeFunction(fnName, params), opts)

	const runCore = (label, command, opts = {}) =>
		controller.dispatchAction(label, () => controller.http.executeCore(command), opts)

	const runRundownCue = async (fnName, selector, allowBlank = false) => {
		const cue = String(selector ?? '').trim()
		if (!cue) {
			if (allowBlank) await runFn(fnName, {}, { refreshAfter: true })
			return
		}
		const id = CUE_UUID.test(cue) ? cue : state.resolveRundownCue(cue)?.id
		if (!id) {
			controller.log('warn', `Unknown cue for '${fnName}'.`)
			return
		}
		await runFn(fnName, { Value: id }, { refreshAfter: true })
	}

	const actions = {
		// --- Switcher ---
		switcher_cut: {
			name: 'Switcher: Cut',
			description: 'Cuts Preview (or an optional target input) to Program on the selected Mix bus.',
			options: [
				{ type: 'dropdown', id: 'mix', label: 'Mix Bus', default: '0', choices: MIX_CHOICES },
				{
					type: 'dropdown',
					id: 'input',
					label: 'Optional Input (UUID or 1-based slot)',
					default: '',
					choices: optionalInputChoices,
					allowCustom: true,
				},
			],
			callback: async (event) => {
				const params = { Mix: event.options.mix ?? '0' }
				if (event.options.input) params.Input = event.options.input
				await runFn('Cut', params)
			},
		},

		switcher_cut_direct: {
			name: 'Switcher: Cut Direct',
			description: 'Cuts the selected input directly to Program without modifying Preview.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input (UUID or 1-based slot)',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoices,
					allowCustom: true,
				},
				{ type: 'dropdown', id: 'mix', label: 'Mix Bus', default: '0', choices: MIX_CHOICES },
			],
			callback: async (event) => {
				await runFn('CutDirect', {
					Input: event.options.input,
					Mix: event.options.mix ?? '0',
				})
			},
		},

		switcher_quick_play: {
			name: 'Switcher: Quick Play',
			description: 'Transitions the selected input to Program using Quick Play settings.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input (UUID or 1-based slot)',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoices,
					allowCustom: true,
				},
				{ type: 'dropdown', id: 'mix', label: 'Mix Bus', default: '0', choices: MIX_CHOICES },
			],
			callback: async (event) => {
				await runFn('QuickPlay', {
					Input: event.options.input,
					Mix: event.options.mix ?? '0',
				})
			},
		},

		switcher_transition: {
			name: 'Switcher: Transition Effect',
			description: 'Triggers a named transition effect (Fade, Wipe, Merge, Stinger1–8, etc.).',
			options: [
				{
					type: 'dropdown',
					id: 'effect',
					label: 'Transition Effect',
					default: 'Fade',
					choices: TRANSITION_EFFECTS.map((effect) => ({ id: effect, label: effect })),
				},
				{
					type: 'number',
					id: 'duration',
					label: 'Duration (ms, 0 = default)',
					default: 500,
					min: 0,
					max: 30000,
				},
				{ type: 'dropdown', id: 'mix', label: 'Mix Bus', default: '0', choices: MIX_CHOICES },
				{
					type: 'dropdown',
					id: 'input',
					label: 'Optional Input (UUID or 1-based slot)',
					default: '',
					choices: optionalInputChoices,
					allowCustom: true,
				},
			],
			callback: async (event) => {
				const effect = String(event.options.effect ?? 'Fade')
				const params = { Mix: event.options.mix ?? '0' }
				const dur = Number(event.options.duration ?? 0)
				if (Number.isFinite(dur) && dur > 0) params.Duration = Math.round(dur)
				if (event.options.input) params.Input = event.options.input
				await runFn(effect, params)
			},
		},

		switcher_transition_slot: {
			name: 'Switcher: Transition Bank Slot (1–4)',
			description: 'Triggers configured Transition 1, 2, 3, or 4.',
			options: [
				{
					type: 'dropdown',
					id: 'slot',
					label: 'Transition Slot',
					default: '1',
					choices: [
						{ id: '1', label: 'Transition 1' },
						{ id: '2', label: 'Transition 2' },
						{ id: '3', label: 'Transition 3' },
						{ id: '4', label: 'Transition 4' },
					],
				},
				{ type: 'dropdown', id: 'mix', label: 'Mix Bus', default: '0', choices: MIX_CHOICES },
				{
					type: 'dropdown',
					id: 'input',
					label: 'Optional Input (UUID or 1-based slot)',
					default: '',
					choices: optionalInputChoices,
					allowCustom: true,
				},
			],
			callback: async (event) => {
				const slot = String(event.options.slot ?? '1')
				const params = { Mix: event.options.mix ?? '0' }
				if (event.options.input) params.Input = event.options.input
				await runFn(`Transition${slot}`, params)
			},
		},

		switcher_preview_input: {
			name: 'Switcher: Set Preview Input',
			description: 'Loads an input into the Preview bus.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input (UUID or 1-based slot)',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoices,
					allowCustom: true,
				},
				{ type: 'dropdown', id: 'mix', label: 'Mix Bus', default: '0', choices: MIX_CHOICES },
			],
			callback: async (event) => {
				await runFn('PreviewInput', {
					Input: event.options.input,
					Mix: event.options.mix ?? '0',
				})
			},
		},

		switcher_active_input: {
			name: 'Switcher: Set Active (Program) Input',
			description: 'Sets an input live on Program via ActiveInput.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input (UUID or 1-based slot)',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoices,
					allowCustom: true,
				},
				{ type: 'dropdown', id: 'mix', label: 'Mix Bus', default: '0', choices: MIX_CHOICES },
			],
			callback: async (event) => {
				await runFn('ActiveInput', {
					Input: event.options.input,
					Mix: event.options.mix ?? '0',
				})
			},
		},

		switcher_fade_to_black: {
			name: 'Switcher: Fade to Black (Main Mix)',
			description: 'Toggles Fade to Black on Main Mix (supported on Main Mix only).',
			options: [
				{
					type: 'number',
					id: 'duration',
					label: 'Duration (ms, 0 = default)',
					default: 0,
					min: 0,
					max: 30000,
				},
			],
			callback: async (event) => {
				const params = {}
				const dur = Number(event.options.duration ?? 0)
				if (Number.isFinite(dur) && dur > 0) params.Duration = Math.round(dur)
				await runFn('FadeToBlack', params)
			},
		},

		switcher_set_fader: {
			name: 'Switcher: Set T-Bar Fader',
			description: 'Sets the manual transition T-Bar position (0–255).',
			options: [
				{ type: 'dropdown', id: 'mix', label: 'Mix Bus', default: '0', choices: MIX_CHOICES },
				{ type: 'number', id: 'value', label: 'Fader Position (0–255)', default: 0, min: 0, max: 255 },
			],
			callback: async (event) => {
				await runFn('SetFader', {
					Mix: event.options.mix ?? '0',
					Value: String(event.options.value ?? 0),
				})
			},
		},

		switcher_reverse_transition: {
			name: 'Switcher: Reverse Active Transition',
			description: 'Reverses an in-progress transition on the selected Mix bus.',
			options: [
				{ type: 'dropdown', id: 'mix', label: 'Mix Bus', default: '0', choices: MIX_CHOICES },
			],
			callback: async (event) => {
				await runFn('ReverseTransition', { Mix: event.options.mix ?? '0' })
			},
		},

		switcher_cancel_transition: {
			name: 'Switcher: Cancel Active Transition',
			description: 'Cancels an in-progress transition on the selected Mix bus.',
			options: [
				{ type: 'dropdown', id: 'mix', label: 'Mix Bus', default: '0', choices: MIX_CHOICES },
			],
			callback: async (event) => {
				await runFn('CancelTransition', { Mix: event.options.mix ?? '0' })
			},
		},

		// --- Overlays 1..8 ---
		overlay_control: {
			name: 'Overlay: Channel 1–8 Control',
			description: 'Toggle, In, Out, Off (cut), or Preview an Overlay channel (1–8).',
			options: [
				{
					type: 'dropdown',
					id: 'channel',
					label: 'Overlay Channel',
					default: '1',
					choices: OVERLAY_CHANNEL_CHOICES,
				},
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Action',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Toggle On/Off' },
						{ id: 'in', label: 'Transition In' },
						{ id: 'out', label: 'Transition Out' },
						{ id: 'off', label: 'Immediate Off' },
						{ id: 'preview', label: 'Preview Overlay' },
					],
				},
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input (for Toggle / In / Preview)',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
					isVisibleExpression:
						'$(options:mode) === "toggle" || $(options:mode) === "in" || $(options:mode) === "preview"',
				},
			],
			callback: async (event) => {
				const ch = String(event.options.channel ?? '1')
				const mode = String(event.options.mode ?? 'toggle')
				let fnName = `OverlayInput${ch}`
				const params = {}
				if (mode === 'toggle') {
					fnName = `OverlayInput${ch}`
					params.Input = event.options.input
				} else if (mode === 'in') {
					fnName = `OverlayInput${ch}In`
					params.Input = event.options.input
				} else if (mode === 'out') {
					fnName = `OverlayInput${ch}Out`
				} else if (mode === 'off') {
					fnName = `OverlayInput${ch}Off`
				} else if (mode === 'preview') {
					fnName = `PreviewOverlayInput${ch}`
					params.Input = event.options.input
				}
				await runFn(fnName, params, { refreshAfter: true })
			},
		},

		overlay_all_off: {
			name: 'Overlay: All Overlays Off',
			description: 'Takes all overlay channels off-air.',
			options: [
				{
					type: 'checkbox',
					id: 'immediate',
					label: 'Immediate Cut Off (skip transition out)',
					default: false,
				},
			],
			callback: async (event) => {
				const params = event.options.immediate ? { Value: 'immediate' } : {}
				await runFn('OverlayInputAllOff', params, { refreshAfter: true })
			},
		},

		// --- Audio Mixer ---
		audio_input_mute: {
			name: 'Audio: Input Mute / On / Off',
			description: 'Toggles or sets audio on/off for an input.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Mode',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Toggle (Audio)' },
						{ id: 'on', label: 'Unmute / Audio On (AudioOn)' },
						{ id: 'off', label: 'Mute / Audio Off (AudioOff)' },
					],
				},
			],
			callback: async (event) => {
				const fnName =
					event.options.mode === 'on'
						? 'AudioOn'
						: event.options.mode === 'off'
							? 'AudioOff'
							: 'Audio'
				await runFn(fnName, { Input: event.options.input })
			},
		},

		audio_input_afv: {
			name: 'Audio: Input Auto-Mix (AFV)',
			description: 'Toggles or sets Audio Follow Video on an input.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Mode',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Toggle (AudioAuto)' },
						{ id: 'on', label: 'Enable AFV (AudioAutoOn)' },
						{ id: 'off', label: 'Disable AFV (AudioAutoOff)' },
					],
				},
			],
			callback: async (event) => {
				const fnName =
					event.options.mode === 'on'
						? 'AudioAutoOn'
						: event.options.mode === 'off'
							? 'AudioAutoOff'
							: 'AudioAuto'
				await runFn(fnName, { Input: event.options.input })
			},
		},

		audio_input_solo: {
			name: 'Audio: Input Solo',
			description: 'Toggles or sets PFL/AFL Solo on an input.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Mode',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Toggle (Solo)' },
						{ id: 'on', label: 'Solo On (SoloOn)' },
						{ id: 'off', label: 'Solo Off (SoloOff)' },
					],
				},
			],
			callback: async (event) => {
				const fnName =
					event.options.mode === 'on'
						? 'SoloOn'
						: event.options.mode === 'off'
							? 'SoloOff'
							: 'Solo'
				await runFn(fnName, { Input: event.options.input })
			},
		},

		audio_input_volume: {
			name: 'Audio: Set / Step Input Volume',
			description: 'Sets an input volume (0–100) or steps relative using += / -=.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Adjustment Mode',
					default: 'set',
					choices: [
						{ id: 'set', label: 'Set Absolute (0–100)' },
						{ id: 'increase', label: 'Increase (+=)' },
						{ id: 'decrease', label: 'Decrease (-=)' },
					],
				},
				{ type: 'number', id: 'amount', label: 'Value / Step', default: 5, min: 0, max: 100 },
			],
			callback: async (event) => {
				await runFn('SetVolume', {
					Input: event.options.input,
					Value: formatRelativeOrAbsolute(event.options.mode, event.options.amount),
				})
			},
		},

		audio_input_bus: {
			name: 'Audio: Input Bus Routing (M, A–G)',
			description: 'Toggles, enables, or disables routing of an input to an audio bus.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'bus',
					label: 'Bus',
					default: 'M',
					choices: [
						{ id: 'M', label: 'Master (M)' },
						...AUX_BUS_CHOICES,
					],
				},
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Mode',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Toggle (AudioBus)' },
						{ id: 'on', label: 'Route On (AudioBusOn)' },
						{ id: 'off', label: 'Route Off (AudioBusOff)' },
					],
				},
			],
			callback: async (event) => {
				const fnName =
					event.options.mode === 'on'
						? 'AudioBusOn'
						: event.options.mode === 'off'
							? 'AudioBusOff'
							: 'AudioBus'
				await runFn(fnName, {
					Input: event.options.input,
					Value: String(event.options.bus ?? 'M'),
				})
			},
		},

		audio_bus_mute: {
			name: 'Audio: Master / Bus A–G Mute',
			description: 'Toggles or sets Master or Bus A–G audio on/off.',
			options: [
				{ type: 'dropdown', id: 'bus', label: 'Audio Bus', default: 'Master', choices: AUDIO_BUS_CHOICES },
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Mode',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Toggle' },
						{ id: 'on', label: 'Audio On (Unmute)' },
						{ id: 'off', label: 'Audio Off (Mute)' },
					],
				},
			],
			callback: async (event) => {
				const bus = String(event.options.bus ?? 'Master')
				const suffix =
					event.options.mode === 'on' ? 'On' : event.options.mode === 'off' ? 'Off' : ''
				const fnName = bus === 'Master' ? `MasterAudio${suffix}` : `Bus${bus}Audio${suffix}`
				await runFn(fnName)
			},
		},

		audio_bus_solo: {
			name: 'Audio: Bus A–G Solo',
			description: 'Toggles or sets Solo on an auxiliary audio bus (A–G).',
			options: [
				{ type: 'dropdown', id: 'bus', label: 'Auxiliary Bus', default: 'A', choices: AUX_BUS_CHOICES },
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Mode',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Toggle (BusXSolo)' },
						{ id: 'on', label: 'Solo On (BusXSoloOn)' },
						{ id: 'off', label: 'Solo Off (BusXSoloOff)' },
					],
				},
			],
			callback: async (event) => {
				const suffix =
					event.options.mode === 'on' ? 'On' : event.options.mode === 'off' ? 'Off' : ''
				await runFn(`BusXSolo${suffix}`, { Value: String(event.options.bus ?? 'A') })
			},
		},

		audio_bus_volume: {
			name: 'Audio: Set / Step Master or Bus A–G Volume',
			description: 'Sets or steps volume for Master or Bus A–G.',
			options: [
				{ type: 'dropdown', id: 'bus', label: 'Audio Bus', default: 'Master', choices: AUDIO_BUS_CHOICES },
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Adjustment Mode',
					default: 'set',
					choices: [
						{ id: 'set', label: 'Set Absolute (0–100)' },
						{ id: 'increase', label: 'Increase (+=)' },
						{ id: 'decrease', label: 'Decrease (-=)' },
					],
				},
				{ type: 'number', id: 'amount', label: 'Value / Step', default: 5, min: 0, max: 100 },
			],
			callback: async (event) => {
				const bus = String(event.options.bus ?? 'Master')
				const fnName = bus === 'Master' ? 'SetMasterVolume' : `SetBus${bus}Volume`
				await runFn(fnName, {
					Value: formatRelativeOrAbsolute(event.options.mode, event.options.amount),
				})
			},
		},

		// --- Outputs ---
		output_recording: {
			name: 'Output: Recording Start / Stop / Toggle',
			description: 'Starts, stops, or toggles Program Recording.',
			options: [
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Action',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Start / Stop Toggle' },
						{ id: 'start', label: 'Start Recording' },
						{ id: 'stop', label: 'Stop Recording' },
					],
				},
			],
			callback: async (event) => {
				const fnName =
					event.options.mode === 'start'
						? 'StartRecording'
						: event.options.mode === 'stop'
							? 'StopRecording'
							: 'StartStopRecording'
				await runFn(fnName, {}, { refreshAfter: true })
			},
		},

		output_recording_pause: {
			name: 'Output: Recording Pause / Resume',
			description: 'Pauses, resumes, or toggles recording pause via CoreCommand::SetRecordingPaused.',
			options: [
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Action',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Toggle Pause' },
						{ id: 'pause', label: 'Pause Recording' },
						{ id: 'resume', label: 'Resume Recording' },
					],
				},
			],
			callback: async (event) => {
				const paused =
					event.options.mode === 'pause'
						? true
						: event.options.mode === 'resume'
							? false
							: !state.outputs.recording.paused
				await runCore('SetRecordingPaused', { SetRecordingPaused: { paused } }, { refreshAfter: true })
			},
		},

		output_streaming: {
			name: 'Output: Streaming Start / Stop / Toggle',
			description: 'Controls all streaming channels or a specific channel (1–3).',
			options: [
				{
					type: 'dropdown',
					id: 'channel',
					label: 'Stream Channel',
					default: 'all',
					choices: [
						{ id: 'all', label: 'All Channels' },
						{ id: '1', label: 'Channel 1' },
						{ id: '2', label: 'Channel 2' },
						{ id: '3', label: 'Channel 3' },
					],
				},
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Action',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Start / Stop Toggle' },
						{ id: 'start', label: 'Start Streaming' },
						{ id: 'stop', label: 'Stop Streaming' },
					],
				},
			],
			callback: async (event) => {
				const fnName =
					event.options.mode === 'start'
						? 'StartStreaming'
						: event.options.mode === 'stop'
							? 'StopStreaming'
							: 'StartStopStreaming'
				const params = {}
				if (event.options.channel && event.options.channel !== 'all') {
					params.Channel = String(event.options.channel)
				}
				await runFn(fnName, params, { refreshAfter: true })
			},
		},

		output_external: {
			name: 'Output: External Output',
			description: 'Starts, stops, or toggles External Output.',
			options: [
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Action',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Start / Stop Toggle' },
						{ id: 'start', label: 'Start External' },
						{ id: 'stop', label: 'Stop External' },
					],
				},
			],
			callback: async (event) => {
				const fnName =
					event.options.mode === 'start'
						? 'StartExternal'
						: event.options.mode === 'stop'
							? 'StopExternal'
							: 'StartStopExternal'
				await runFn(fnName, {}, { refreshAfter: true })
			},
		},

		output_virtual_camera: {
			name: 'Output: Virtual Camera',
			description: 'Starts, stops, or toggles Virtual Camera.',
			options: [
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Action',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Toggle Virtual Camera' },
						{ id: 'start', label: 'Start Virtual Camera' },
						{ id: 'stop', label: 'Stop Virtual Camera' },
					],
				},
			],
			callback: async (event) => {
				const fnName =
					event.options.mode === 'start'
						? 'StartVirtualCamera'
						: event.options.mode === 'stop'
							? 'StopVirtualCamera'
							: 'ToggleVirtualCamera'
				await runFn(fnName, {}, { refreshAfter: true, refreshDiagnostics: true })
			},
		},

		output_iso_recorder: {
			name: 'Output: ISO Recorder (MultiCorder)',
			description: 'Starts, stops, or toggles multi-track ISO Recording.',
			options: [
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Action',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Start / Stop Toggle (StartStopIsoRecord)' },
						{ id: 'start', label: 'Start ISO Recorder (StartIsoRecord)' },
						{ id: 'stop', label: 'Stop ISO Recorder (StopIsoRecord)' },
					],
				},
			],
			callback: async (event) => {
				const fnName =
					event.options.mode === 'start'
						? 'StartIsoRecord'
						: event.options.mode === 'stop'
							? 'StopIsoRecord'
							: 'StartStopIsoRecord'
				await runFn(fnName, {}, { refreshAfter: true })
			},
		},

		output_fullscreen: {
			name: 'Output: Fullscreen 1 / 2',
			description: 'Toggles or sets Fullscreen output 1 or 2 independently.',
			options: [
				{
					type: 'dropdown',
					id: 'output',
					label: 'Fullscreen Output',
					default: '1',
					choices: [
						{ id: '1', label: 'Fullscreen 1' },
						{ id: '2', label: 'Fullscreen 2' },
					],
				},
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Action',
					default: 'toggle',
					choices: [
						{ id: 'toggle', label: 'Toggle' },
						{ id: 'on', label: 'On' },
						{ id: 'off', label: 'Off' },
					],
				},
			],
			callback: async (event) => {
				const prefix = String(event.options.output) === '2' ? 'Fullscreen2' : 'Fullscreen'
				const suffix =
					event.options.mode === 'on' ? 'On' : event.options.mode === 'off' ? 'Off' : ''
				await runFn(`${prefix}${suffix}`, {}, { refreshAfter: true })
			},
		},

		// --- Media ---
		media_transport: {
			name: 'Media: Play / Pause / Restart',
			description: 'Controls playback transport on a time-based media or playlist input.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'action',
					label: 'Transport Action',
					default: 'PlayPause',
					choices: [
						{ id: 'PlayPause', label: 'Play / Pause Toggle' },
						{ id: 'Play', label: 'Play' },
						{ id: 'Pause', label: 'Pause' },
						{ id: 'Restart', label: 'Restart' },
					],
				},
			],
			callback: async (event) => {
				await runFn(String(event.options.action ?? 'PlayPause'), {
					Input: event.options.input,
				})
			},
		},

		media_set_position: {
			name: 'Media: Seek / Step Position (ms)',
			description: 'Seeks to an absolute millisecond position or jumps forward/backward.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Seek Mode',
					default: 'set',
					choices: [
						{ id: 'set', label: 'Absolute Position (ms)' },
						{ id: 'increase', label: 'Jump Forward (+= ms)' },
						{ id: 'decrease', label: 'Jump Backward (-= ms)' },
					],
				},
				{ type: 'number', id: 'positionMs', label: 'Milliseconds', default: 5000, min: 0, max: 86400000 },
			],
			callback: async (event) => {
				await runFn('SetPosition', {
					Input: event.options.input,
					Value: formatRelativeOrAbsolute(event.options.mode, Math.round(Number(event.options.positionMs ?? 0))),
				})
			},
		},

		media_loop: {
			name: 'Media: Loop On / Off',
			description: 'Enables or disables looping on a media input.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Loop Mode',
					default: 'LoopOn',
					choices: [
						{ id: 'LoopOn', label: 'Loop On' },
						{ id: 'LoopOff', label: 'Loop Off' },
					],
				},
			],
			callback: async (event) => {
				await runFn(String(event.options.mode ?? 'LoopOn'), { Input: event.options.input })
			},
		},

		media_playlist_nav: {
			name: 'Media: Playlist Next / Previous Item',
			description: 'Advances or steps back inside a Playlist input.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Playlist Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'direction',
					label: 'Direction',
					default: 'NextItem',
					choices: [
						{ id: 'NextItem', label: 'Next Item' },
						{ id: 'PreviousItem', label: 'Previous Item' },
					],
				},
			],
			callback: async (event) => {
				await runFn(String(event.options.direction ?? 'NextItem'), { Input: event.options.input })
			},
		},

		media_playlist_select: {
			name: 'Media: Playlist Select Item (1-based)',
			description: 'Selects a specific 1-based item index inside a Playlist input.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Playlist Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{ type: 'number', id: 'index', label: 'Item Index (1-based)', default: 1, min: 1, max: 1000 },
			],
			callback: async (event) => {
				await runFn('SelectIndex', {
					Input: event.options.input,
					Value: String(Math.round(Number(event.options.index ?? 1))),
				})
			},
		},

		// --- Instant Replay ---
		replay_recording: {
			name: 'Replay: Recording Start / Stop / Toggle',
			description: 'Controls Instant Replay rolling buffer capture.',
			options: [
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Action',
					default: 'ReplayToggleRecording',
					choices: [
						{ id: 'ReplayToggleRecording', label: 'Toggle Recording' },
						{ id: 'ReplayStartRecording', label: 'Start Recording' },
						{ id: 'ReplayStopRecording', label: 'Stop Recording' },
					],
				},
			],
			callback: async (event) => {
				await runFn(String(event.options.mode ?? 'ReplayToggleRecording'), {}, { refreshAfter: true })
			},
		},

		replay_mark: {
			name: 'Replay: Mark In / Out / Last Seconds / Cancel',
			description: 'Marks highlight events in Instant Replay.',
			options: [
				{
					type: 'dropdown',
					id: 'action',
					label: 'Mark Action',
					default: 'ReplayMarkInOut',
					choices: [
						{ id: 'ReplayMarkInOut', label: 'Quick Mark Last N Seconds (ReplayMarkInOut)' },
						{ id: 'ReplayMarkIn', label: 'Mark In' },
						{ id: 'ReplayMarkOut', label: 'Mark Out' },
						{ id: 'ReplayMarkCancel', label: 'Cancel Pending Mark' },
					],
				},
				{
					type: 'number',
					id: 'seconds',
					label: 'Seconds (0 = studio default)',
					default: 0,
					min: 0,
					max: 120,
					isVisibleExpression: '$(options:action) === "ReplayMarkInOut"',
				},
			],
			callback: async (event) => {
				const fnName = String(event.options.action ?? 'ReplayMarkInOut')
				const params = {}
				if (fnName === 'ReplayMarkInOut') {
					const secs = Number(event.options.seconds ?? 0)
					if (Number.isFinite(secs) && secs > 0) params.Value = String(Math.round(secs))
				}
				await runFn(fnName, params, { refreshAfter: true })
			},
		},

		replay_transport: {
			name: 'Replay: Transport & On-Air Routing',
			description: 'Controls playback transport and To-Air / Return-to-Live transitions on the selected replay channel.',
			options: [
				{
					type: 'dropdown',
					id: 'action',
					label: 'Action',
					default: 'ReplayPlayPause',
					choices: [
						{ id: 'ReplayPlayPause', label: 'Play / Pause Toggle' },
						{ id: 'ReplayPlay', label: 'Play' },
						{ id: 'ReplayPause', label: 'Pause' },
						{ id: 'ReplayStop', label: 'Stop' },
						{ id: 'ReplayLive', label: 'Jump to Live Edge' },
						{ id: 'ReplayTransitionToAir', label: 'Transition Replay To Air' },
						{ id: 'ReplayReturnToLive', label: 'Return To Live' },
					],
				},
			],
			callback: async (event) => {
				await runFn(String(event.options.action ?? 'ReplayPlayPause'), {}, { refreshAfter: true })
			},
		},

		replay_play_events: {
			name: 'Replay: Play Last / By Index / All Events',
			description: 'Plays replay highlight events on the active channel (optionally transitioning to air).',
			options: [
				{
					type: 'dropdown',
					id: 'action',
					label: 'Event Action',
					default: 'ReplayPlayLastEvent',
					choices: [
						{ id: 'ReplayPlayLastEvent', label: 'Play Last Event' },
						{ id: 'ReplayPlayLastEventToOutput', label: 'Play Last Event To Air' },
						{ id: 'ReplayPlayEventByIndex', label: 'Play Event By Index (1-based)' },
						{ id: 'ReplayPlayEventByIndexToOutput', label: 'Play Event By Index To Air' },
						{ id: 'ReplayPlayAllEvents', label: 'Play All Events in Bank' },
						{ id: 'ReplayPlayAllEventsToOutput', label: 'Play All Events in Bank To Air' },
					],
				},
				{
					type: 'number',
					id: 'index',
					label: 'Event Index in Bank (1-based)',
					default: 1,
					min: 1,
					max: 256,
					isVisibleExpression:
						'$(options:action) === "ReplayPlayEventByIndex" || $(options:action) === "ReplayPlayEventByIndexToOutput"',
				},
			],
			callback: async (event) => {
				const fnName = String(event.options.action ?? 'ReplayPlayLastEvent')
				const params = {}
				if (fnName.startsWith('ReplayPlayEventByIndex')) {
					params.Value = String(Math.round(Number(event.options.index ?? 1)))
				}
				await runFn(fnName, params, { refreshAfter: true })
			},
		},

		replay_speed: {
			name: 'Replay: Set / Change Speed',
			description: 'Sets absolute speed (0.10–1.00) or applies a relative delta.',
			options: [
				{
					type: 'dropdown',
					id: 'action',
					label: 'Mode',
					default: 'ReplaySetSpeed',
					choices: [
						{ id: 'ReplaySetSpeed', label: 'Set Speed (0.10–1.00)' },
						{ id: 'ReplayChangeSpeed', label: 'Change Speed (+/- delta)' },
					],
				},
				{ type: 'number', id: 'value', label: 'Speed / Delta', default: 0.5, min: -1, max: 1, step: 0.05 },
			],
			callback: async (event) => {
				await runFn(String(event.options.action ?? 'ReplaySetSpeed'), {
					Value: String(event.options.value ?? 0.5),
				})
			},
		},

		replay_select_camera: {
			name: 'Replay: Select Camera (1–4)',
			description: 'Switches the active Replay camera angle (1–4).',
			options: [
				{
					type: 'dropdown',
					id: 'camera',
					label: 'Camera Angle',
					default: '1',
					choices: [
						{ id: '1', label: 'Camera 1' },
						{ id: '2', label: 'Camera 2' },
						{ id: '3', label: 'Camera 3' },
						{ id: '4', label: 'Camera 4' },
					],
				},
			],
			callback: async (event) => {
				await runFn('ReplaySelectCamera', { Value: String(event.options.camera ?? '1') })
			},
		},

		replay_select_bank: {
			name: 'Replay: Select Bank (1–8)',
			description: 'Selects the active Replay highlight bank (1–8).',
			options: [
				{
					type: 'dropdown',
					id: 'bank',
					label: 'Bank',
					default: '1',
					choices: Array.from({ length: 8 }, (_, i) => ({
						id: String(i + 1),
						label: `Bank ${i + 1}`,
					})),
				},
			],
			callback: async (event) => {
				await runFn('ReplaySelectBank', { Value: String(event.options.bank ?? '1') })
			},
		},

		replay_select_channel: {
			name: 'Replay: Select Channel (A / B)',
			description: 'Selects Replay Channel A or B for subsequent replay commands.',
			options: [
				{
					type: 'dropdown',
					id: 'channel',
					label: 'Replay Channel',
					default: 'A',
					choices: [
						{ id: 'A', label: 'Channel A' },
						{ id: 'B', label: 'Channel B' },
					],
				},
			],
			callback: async (event) => {
				await runFn('ReplaySelectChannel', { Value: String(event.options.channel ?? 'A') })
			},
		},

		// --- Titles & Data Sources ---
		title_animation: {
			name: 'Title: Animation Phase Control',
			description: 'Controls title animation via POST /api/v1/titles/{input}/animation.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Title Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'action',
					label: 'Phase Action',
					default: 'intro',
					choices: [
						{ id: 'intro', label: 'Intro' },
						{ id: 'outro', label: 'Outro' },
						{ id: 'hold', label: 'Hold' },
						{ id: 'hide', label: 'Hide' },
						{ id: 'pause', label: 'Pause' },
						{ id: 'resume', label: 'Resume' },
					],
				},
			],
			callback: async (event) => {
				await controller.dispatchAction('TitleAnimation', () =>
					controller.http.triggerTitleAnimation(
						event.options.input,
						String(event.options.action ?? 'intro'),
					),
				)
			},
		},

		data_source_control: {
			name: 'Data Source: Row Navigation & Refresh',
			description: 'Steps, selects a zero-based row, or refreshes a live data source.',
			options: [
				{
					type: 'dropdown',
					id: 'source',
					label: 'Data Source (UUID or Name)',
					default: dataSourceChoices[0]?.id ?? '',
					choices: dataSourceChoices,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'action',
					label: 'Action',
					default: 'DataSourceNextRow',
					choices: [
						{ id: 'DataSourceNextRow', label: 'Next Row' },
						{ id: 'DataSourcePreviousRow', label: 'Previous Row' },
						{ id: 'DataSourceSelectRow', label: 'Select Row (0-based)' },
						{ id: 'DataSourceRefresh', label: 'Refresh Now' },
					],
				},
				{
					type: 'number',
					id: 'row',
					label: 'Row Index (0-based)',
					default: 0,
					min: 0,
					max: 100000,
					isVisibleExpression: '$(options:action) === "DataSourceSelectRow"',
				},
			],
			callback: async (event) => {
				const fnName = String(event.options.action ?? 'DataSourceNextRow')
				const source = String(event.options.source ?? '').trim()
				if (!source) return
				const value =
					fnName === 'DataSourceSelectRow'
						? `${source},${Math.round(Number(event.options.row ?? 0))}`
						: source
				await runFn(fnName, { Value: value })
			},
		},

		// --- PTZ ---
		ptz_preset: {
			name: 'PTZ: Recall / Save Preset (1–16)',
			description: 'Recalls or saves a camera PTZ preset slot (1–16).',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Camera Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'action',
					label: 'Action',
					default: 'PTZRecallPreset',
					choices: [
						{ id: 'PTZRecallPreset', label: 'Recall Preset' },
						{ id: 'PTZSavePreset', label: 'Save Preset' },
					],
				},
				{ type: 'number', id: 'slot', label: 'Preset Slot (1–16)', default: 1, min: 1, max: 16 },
				{
					type: 'textinput',
					id: 'name',
					label: 'Optional Preset Name (for Save)',
					default: '',
					isVisibleExpression: '$(options:action) === "PTZSavePreset"',
				},
			],
			callback: async (event) => {
				const fnName = String(event.options.action ?? 'PTZRecallPreset')
				const slot = Math.round(Number(event.options.slot ?? 1))
				const name = String(event.options.name ?? '').trim()
				const value = fnName === 'PTZSavePreset' && name ? `${slot},${name}` : String(slot)
				await runFn(fnName, { Input: event.options.input, Value: value })
			},
		},

		ptz_home_stop: {
			name: 'PTZ: Home / Stop',
			description: 'Sends PTZ Home or Stop to a PTZ-enabled camera input.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Camera Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'action',
					label: 'Action',
					default: 'PTZStop',
					choices: [
						{ id: 'PTZStop', label: 'Stop Movement' },
						{ id: 'PTZHome', label: 'Go Home' },
					],
				},
			],
			callback: async (event) => {
				await runFn(String(event.options.action ?? 'PTZStop'), { Input: event.options.input })
			},
		},

		ptz_move: {
			name: 'PTZ: Move / Zoom / Focus',
			description: 'Drives continuous PTZ movement, zoom, or focus on a PTZ camera input.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Camera Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'action',
					label: 'Command',
					default: 'PTZMoveUp',
					choices: [
						{ id: 'PTZMoveUp', label: 'Tilt Up' },
						{ id: 'PTZMoveDown', label: 'Tilt Down' },
						{ id: 'PTZMoveLeft', label: 'Pan Left' },
						{ id: 'PTZMoveRight', label: 'Pan Right' },
						{ id: 'PTZMoveUpLeft', label: 'Move Up-Left' },
						{ id: 'PTZMoveUpRight', label: 'Move Up-Right' },
						{ id: 'PTZMoveDownLeft', label: 'Move Down-Left' },
						{ id: 'PTZMoveDownRight', label: 'Move Down-Right' },
						{ id: 'PTZZoomIn', label: 'Zoom In' },
						{ id: 'PTZZoomOut', label: 'Zoom Out' },
						{ id: 'PTZFocusNear', label: 'Focus Near' },
						{ id: 'PTZFocusFar', label: 'Focus Far' },
						{ id: 'PTZFocusAuto', label: 'Auto Focus' },
					],
				},
				{
					type: 'number',
					id: 'speed',
					label: 'Speed (0.0–1.0, 0 = camera default)',
					default: 0.5,
					min: 0,
					max: 1,
					step: 0.05,
					isVisibleExpression: '$(options:action) !== "PTZFocusAuto"',
				},
			],
			callback: async (event) => {
				const fnName = String(event.options.action ?? 'PTZMoveUp')
				const params = { Input: event.options.input }
				if (fnName !== 'PTZFocusAuto') {
					const speed = Number(event.options.speed ?? 0)
					if (Number.isFinite(speed) && speed > 0) params.Value = String(speed)
				}
				await runFn(fnName, params)
			},
		},
	}

	if (state.hasCapability('dual_canvas')) {
		actions.dual_canvas_toggle = {
			name: 'Toggle vertical canvas', options: [],
			callback: () => runFn('ToggleDualCanvas', {}, { refreshAfter: true }),
		}
		actions.dual_canvas_safe_area = {
			name: 'Set vertical safe area',
			options: [{
				type: 'dropdown', id: 'guide', label: 'Safe area', default: 'None',
				choices: ['None', 'Reels', 'TikTok', 'Shorts', 'Broadcast9x16'].map((id) => ({
					id, label: id === 'Broadcast9x16' ? 'Broadcast 9:16' : id,
				})),
			}],
			callback: ({ options }) => runFn('SetDualCanvasSafeArea', { Value: options.guide }, { refreshAfter: true }),
		}
		actions.dual_canvas_program = {
			name: 'Select independent vertical program',
			options: [{
				type: 'dropdown', id: 'input', label: 'Program input', default: '',
				choices: [{ id: '', label: 'Clear' }, ...inputChoices],
			}],
			callback: ({ options }) => runFn('SetDualCanvasProgram', { Input: options.input ?? '' }, { refreshAfter: true }),
		}
	}

	// --- Optional v1.2.0 Extension: Media Cues (#25) ---
	if (state.supportsMediaCues()) {
		actions.media_jump_to_cue = {
			name: 'Media Cue: Jump to Cue (v1.2.0)',
			description: 'Jumps a media/playlist input to a specific cue UUID or label via JumpToCue.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'textinput',
					id: 'cue',
					label: 'Cue UUID or Label',
					default: '',
				},
			],
			callback: async (event) => {
				const cue = String(event.options.cue ?? '').trim()
				if (!cue) return
				const input = event.options.input
				const id = CUE_UUID.test(cue) ? cue : state.resolveMediaCue(input, cue)?.id
				if (!id) {
					controller.log('warn', "Unknown cue for 'JumpToCue'.")
					return
				}
				await runFn('JumpToCue', { Input: input, Value: id }, { refreshAfter: true })
			},
		}

		actions.media_cue_step = {
			name: 'Media Cue: Next / Previous Cue (v1.2.0)',
			description: 'Jumps to the next or previous cue point on a media/playlist input.',
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoicesWithSpecial,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'direction',
					label: 'Direction',
					default: 'NextCue',
					choices: [
						{ id: 'NextCue', label: 'Next Cue' },
						{ id: 'PreviousCue', label: 'Previous Cue' },
					],
				},
			],
			callback: async (event) => {
				await runFn(
					String(event.options.direction ?? 'NextCue'),
					{ Input: event.options.input },
					{ refreshAfter: true },
				)
			},
		}
	}

	// Broadcast audio (v1.6.0)
	if (state.hasCapability('audio_auto_ducking')) {
		actions.audio_ducking_toggle = {
			name: 'Audio: Toggle Auto-Ducking',
			options: [],
			callback: () => runFn('ToggleDucking', {}, { refreshAfter: true }),
		}
		actions.audio_ducking_set_enabled = {
			name: 'Audio: Set Auto-Ducking',
			options: [{
				type: 'dropdown', id: 'enabled', label: 'State', default: 'true',
				choices: [{ id: 'true', label: 'On' }, { id: 'false', label: 'Off' }],
			}],
			callback: ({ options }) => runFn('SetDuckingEnabled', { Value: String(options.enabled) === 'false' ? 'false' : 'true' }, { refreshAfter: true }),
		}
	}
	if (state.hasCapability('broadcast_audio_dsp')) {
		const presets = ['Flat', 'BroadcastVoice', 'PodcastVocal', 'MusicBed', 'MasterEbuR128', 'MasterStreaming14']
		const buses = ['M', 'A', 'B', 'C', 'D', 'E', 'F', 'G'].map((bus) => ({
			id: 'bus:' + bus, label: bus === 'M' ? 'Master' : 'Bus ' + bus,
		}))
		actions.audio_dsp_apply_preset = {
			name: 'Audio: Apply DSP Preset',
			options: [
				{ type: 'dropdown', id: 'target', label: 'Input / Bus', default: 'bus:M', choices: [...buses, ...inputChoices] },
				{ type: 'dropdown', id: 'preset', label: 'Preset', default: 'Flat', choices: presets.map((id) => ({ id, label: id })) },
			],
			callback: ({ options }) => {
				const target = String(options.target)
				const params = target.startsWith('bus:') ? { Bus: target.slice(4) } : { Input: target }
				return runFn('ApplyAudioDspPreset', { ...params, Value: options.preset }, { refreshAfter: true })
			},
		}
		actions.audio_reset_loudness = {
			name: 'Audio: Reset Loudness',
			options: [],
			callback: () => runFn('ResetLoudness', {}, { refreshAfter: true }),
		}
	}

	// --- Optional v1.5.0 Extension: Voice-Activity Auto-Switching (#39) ---
	if (state.supportsAutoSwitch()) {
		actions.auto_switch_toggle = {
			name: 'Auto-Switch: Toggle Arm / Disarm (v1.5.0)',
			description: 'Arms or disarms voice-activity auto-switching via ToggleAutoSwitch.',
			options: [],
			callback: async () => {
				await runFn('ToggleAutoSwitch', {}, { refreshAfter: true })
			},
		}

		actions.auto_switch_set_enabled = {
			name: 'Auto-Switch: Arm / Disarm (v1.5.0)',
			description: 'Explicitly arms or disarms voice-activity auto-switching via SetAutoSwitchEnabled.',
			options: [
				{
					type: 'dropdown',
					id: 'enabled',
					label: 'State',
					default: 'true',
					choices: [
						{ id: 'true', label: 'Arm' },
						{ id: 'false', label: 'Disarm' },
					],
				},
			],
			callback: async (event) => {
				const enabled = String(event.options.enabled) === 'false' ? 'false' : 'true'
				await runFn('SetAutoSwitchEnabled', { Value: enabled }, { refreshAfter: true })
			},
		}

		actions.auto_switch_resume = {
			name: 'Auto-Switch: Resume After Manual Override (v1.5.0)',
			description: 'Cancels a manual-override hold immediately via ResumeAutoSwitch.',
			options: [],
			callback: async () => {
				await runFn('ResumeAutoSwitch', {}, { refreshAfter: true })
			},
		}
	}

	// --- Optional v1.2.0 Extension: Live Show Rundown (#26) ---
	if (state.supportsRundown()) {
		const cueChoices = state.getRundownCueChoices()
		const skipCueChoices = state.getRundownCueChoices({ includeArmedNext: true })

		actions.rundown_go = {
			name: 'Rundown: GO (v1.2.0)',
			description: 'Executes the currently armed next cue via RundownGo.',
			options: [],
			callback: async () => {
				await runFn('RundownGo', {}, { refreshAfter: true })
			},
		}

		actions.rundown_hold = {
			name: 'Rundown: HOLD Toggle / On / Off (v1.2.0)',
			description: 'Toggles or sets Rundown HOLD state via RundownHold / On / Off.',
			options: [
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Mode',
					default: 'RundownHold',
					choices: [
						{ id: 'RundownHold', label: 'Toggle HOLD' },
						{ id: 'RundownHoldOn', label: 'Engage HOLD' },
						{ id: 'RundownHoldOff', label: 'Release HOLD' },
					],
				},
			],
			callback: async (event) => {
				await runFn(String(event.options.mode ?? 'RundownHold'), {}, { refreshAfter: true })
			},
		}

		actions.rundown_skip = {
			name: 'Rundown: SKIP Cue (v1.2.0)',
			description: 'Skips the armed next cue or a cue selected by UUID or 1-based number.',
			options: [
				{
					type: 'dropdown',
					id: 'cue',
					label: 'Target Cue (blank = Armed Next)',
					default: '',
					choices: skipCueChoices,
					allowCustom: true,
				},
			],
			callback: (event) => runRundownCue('RundownSkip', event.options.cue, true),
		}

		actions.rundown_auto_advance = {
			name: 'Rundown: Auto-Advance Toggle / On / Off (v1.2.0)',
			description: 'Toggles or sets global Rundown Auto-Advance.',
			options: [
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Mode',
					default: 'RundownAutoAdvance',
					choices: [
						{ id: 'RundownAutoAdvance', label: 'Toggle Auto-Advance' },
						{ id: 'RundownAutoAdvanceOn', label: 'Enable Auto-Advance' },
						{ id: 'RundownAutoAdvanceOff', label: 'Disable Auto-Advance' },
					],
				},
			],
			callback: async (event) => {
				await runFn(String(event.options.mode ?? 'RundownAutoAdvance'), {}, { refreshAfter: true })
			},
		}

		actions.rundown_select_next = {
			name: 'Rundown: Select Next Cue (v1.2.0)',
			description: 'Arms a specific rundown cue as Next without firing GO.',
			options: [
				{
					type: 'dropdown',
					id: 'cue',
					label: 'Cue (UUID or 1-based number)',
					default: cueChoices[0]?.id ?? '',
					choices: cueChoices,
					allowCustom: true,
				},
			],
			callback: (event) => runRundownCue('RundownSelectNext', event.options.cue),
		}

		actions.rundown_stop = {
			name: 'Rundown: Stop / Disarm (v1.2.0)',
			description: 'Disarms the rundown back to Idle without cutting Main Program.',
			options: [],
			callback: async () => {
				await runFn('RundownStop', {}, { refreshAfter: true })
			},
		}
	}

	// --- Optional v1.5.0 extension: Live Captions (#38) ---
	if (state.hasCapability('live_captions')) {
		actions.captions_toggle = {
			name: 'Captions: Toggle',
			description: 'Toggles live captions on Program and configured vertical output.',
			options: [],
			callback: async () => runFn('ToggleCaptions', {}, { refreshAfter: true }),
		}
		actions.captions_set_enabled = {
			name: 'Captions: Set Enabled',
			description: 'Explicitly enables or disables live captions.',
			options: [{ type: 'dropdown', id: 'enabled', label: 'Enabled', default: 'true', choices: [
				{ id: 'true', label: 'Enable' }, { id: 'false', label: 'Disable' },
			] }],
			callback: async (event) => runFn('SetCaptionsEnabled', { Value: event.options.enabled }, { refreshAfter: true }),
		}
		actions.captions_push_text = {
			name: 'Captions: Push Live Text',
			description: 'Publishes final live caption text; speaker is optional.',
			options: [
				{ type: 'textinput', id: 'text', label: 'Caption text', default: '', useVariables: true },
				{ type: 'textinput', id: 'speaker', label: 'Speaker (optional)', default: '', useVariables: true },
			],
			callback: async (event) => runFn('PushCaptionText', { Value: event.options.text, SelectedName: event.options.speaker }, { refreshAfter: true }),
		}
		actions.captions_clear = {
			name: 'Captions: Clear', description: 'Clears active and interim captions immediately.', options: [],
			callback: async () => runFn('ClearCaptions', {}, { refreshAfter: true }),
		}
	}

	// --- Optional v1.6.0 extension: Multi-Step Macros (#44) ---
	if (state.supportsMacros()) {
		const macroChoices = state.macros.list.map((m) => ({ id: m.id, label: m.name }))
		actions.macro_run = {
			name: 'Macro: Run',
			description: 'Runs a saved multi-step macro by UUID or name.',
			options: [
				{
					type: 'dropdown',
					id: 'macro',
					label: 'Macro (UUID or name)',
					default: macroChoices[0]?.id ?? '',
					choices: macroChoices,
					allowCustom: true,
				},
			],
			callback: async (event) => runFn('RunMacro', { Value: String(event.options.macro ?? '') }, { refreshAfter: true }),
		}
		actions.macro_stop = {
			name: 'Macro: Stop',
			description: 'Stops a running macro by UUID.',
			options: [
				{
					type: 'dropdown',
					id: 'macro',
					label: 'Macro (UUID)',
					default: macroChoices[0]?.id ?? '',
					choices: macroChoices,
					allowCustom: true,
				},
			],
			callback: async (event) => runFn('StopMacro', { Value: String(event.options.macro ?? '') }, { refreshAfter: true }),
		}
		actions.macro_stop_all = {
			name: 'Macro: Stop All',
			description: 'Stops every currently running macro immediately.',
			options: [],
			callback: async () => runFn('StopAllMacros', {}, { refreshAfter: true }),
		}
	}

	return actions
}
