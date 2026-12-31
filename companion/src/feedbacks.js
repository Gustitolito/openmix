/**
 * Companion API 2.x boolean feedback definitions for OpenMix Studio.
 */

import {
	AUDIO_BUS_CHOICES,
	COLORS,
	MIX_CHOICES,
	OVERLAY_CHANNEL_CHOICES,
} from './constants.js'

export function getFeedbackDefinitions(state) {
	const inputChoices = state.getInputChoices()
	const overlayInputChoices = [{ id: 'any', label: 'Any Input' }, ...inputChoices]

	const feedbacks = {
		input_tally: {
			type: 'boolean',
			name: 'Switcher: Input Tally (Program / Preview)',
			description: 'Highlights when the selected input is on Program or Preview for Main or Mix 2–4.',
			defaultStyle: {
				bgcolor: COLORS.RED,
				color: COLORS.WHITE,
			},
			options: [
				{
					type: 'dropdown',
					id: 'mix',
					label: 'Mix Bus',
					default: '0',
					choices: MIX_CHOICES,
				},
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input (UUID or 1-based slot)',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoices,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'state',
					label: 'Tally State',
					default: 'program',
					choices: [
						{ id: 'program', label: 'Program (On Air)' },
						{ id: 'preview', label: 'Preview' },
					],
				},
			],
			callback: (feedback) => {
				const mixIdx = Number.parseInt(String(feedback.options.mix ?? '0'), 10)
				if (!Number.isInteger(mixIdx) || mixIdx < 0 || mixIdx > 3) return false
				const input = state.resolveInput(feedback.options.input, mixIdx)
				if (!input) return false

				if (mixIdx === 0) {
					if (state.tallyBySlot.has(input.slot)) {
						const digit = state.tallyBySlot.get(input.slot)
						return feedback.options.state === 'program' ? digit === '1' : digit === '2'
					}
					return feedback.options.state === 'program'
						? state.mixes[0].program === input.id
						: state.mixes[0].preview === input.id
				}

				const mix = state.mixes[mixIdx]
				return feedback.options.state === 'program'
					? mix.program === input.id
					: mix.preview === input.id
			},
		},

		overlay_state: {
			type: 'boolean',
			name: 'Overlay: Channel On-Air / Previewing',
			description: 'Highlights when an overlay channel (1–8) is On-Air or Previewing.',
			defaultStyle: {
				bgcolor: COLORS.RED,
				color: COLORS.WHITE,
			},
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
					id: 'state',
					label: 'State',
					default: 'on_air',
					choices: [
						{ id: 'on_air', label: 'On-Air' },
						{ id: 'previewing', label: 'Previewing' },
					],
				},
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input Filter',
					default: 'any',
					choices: overlayInputChoices,
					allowCustom: true,
				},
			],
			callback: (feedback) => {
				const ch = Number.parseInt(String(feedback.options.channel ?? '1'), 10)
				const ov = state.overlays[ch - 1]
				if (!ov) return false
				const stateMatches =
					feedback.options.state === 'previewing' ? ov.previewing : ov.active
				if (!stateMatches) return false
				const filter = String(feedback.options.input ?? 'any')
				if (!filter || filter === 'any') return true
				const input = state.resolveInput(filter, 0)
				return Boolean(input && ov.input === input.id)
			},
		},

		fade_to_black: {
			type: 'boolean',
			name: 'Switcher: Fade to Black Active',
			description: 'Highlights while Fade to Black is active on Main Mix.',
			defaultStyle: {
				bgcolor: COLORS.RED,
				color: COLORS.WHITE,
			},
			options: [],
			callback: () => Boolean(state.mixes[0].fadeToBlack),
		},

		recording_state: {
			type: 'boolean',
			name: 'Output: Recording State',
			description: 'Highlights when Program Recording is active or paused.',
			defaultStyle: {
				bgcolor: COLORS.RED,
				color: COLORS.WHITE,
			},
			options: [
				{
					type: 'dropdown',
					id: 'mode',
					label: 'Condition',
					default: 'active',
					choices: [
						{ id: 'active', label: 'Active (Recording or Paused)' },
						{ id: 'recording_unpaused', label: 'Actively Recording (Not Paused)' },
						{ id: 'paused', label: 'Paused' },
					],
				},
			],
			callback: (feedback) => {
				const rec = state.outputs.recording
				switch (feedback.options.mode) {
					case 'paused':
						return rec.active && rec.paused
					case 'recording_unpaused':
						return rec.active && !rec.paused
					default:
						return rec.active
				}
			},
		},

		streaming_state: {
			type: 'boolean',
			name: 'Output: Streaming State',
			description: 'Highlights when any or a specific streaming channel (1–3) is active, live, or in error.',
			defaultStyle: {
				bgcolor: COLORS.RED,
				color: COLORS.WHITE,
			},
			options: [
				{
					type: 'dropdown',
					id: 'channel',
					label: 'Stream Channel',
					default: 'any',
					choices: [
						{ id: 'any', label: 'Any Channel' },
						{ id: '1', label: 'Stream 1' },
						{ id: '2', label: 'Stream 2' },
						{ id: '3', label: 'Stream 3' },
					],
				},
				{
					type: 'dropdown',
					id: 'match',
					label: 'Condition',
					default: 'active',
					choices: [
						{ id: 'active', label: 'Active (Connecting / Live / Reconnecting)' },
						{ id: 'live', label: 'Live' },
						{ id: 'error', label: 'Error' },
					],
				},
			],
			callback: (feedback) => {
				const match = feedback.options.match ?? 'active'
				const channelOpt = String(feedback.options.channel ?? 'any')
				if (channelOpt === 'any') {
					if (match === 'live') {
						return state.outputs.streaming.channels.some((c) => c.status.isLive)
					}
					if (match === 'error') {
						return state.outputs.streaming.channels.some((c) => c.status.isError)
					}
					return (
						state.outputs.streaming.anyActive ||
						state.outputs.streaming.channels.some((c) => c.status.isActive)
					)
				}
				const idx = Number.parseInt(channelOpt, 10) - 1
				const ch = state.outputs.streaming.channels[idx]
				if (!ch) return false
				if (match === 'live') return ch.status.isLive
				if (match === 'error') return ch.status.isError
				return ch.status.isActive
			},
		},

		iso_recorder_active: {
			type: 'boolean',
			name: 'Output: ISO Recorder (MultiCorder) Active',
			description: 'Highlights while ISO multi-track recording is active.',
			defaultStyle: {
				bgcolor: COLORS.RED,
				color: COLORS.WHITE,
			},
			options: [],
			callback: () => Boolean(state.outputs.isoRecorder.active),
		},

		external_output_active: {
			type: 'boolean',
			name: 'Output: External Output Active',
			description: 'Highlights while External output is active.',
			defaultStyle: {
				bgcolor: COLORS.RED,
				color: COLORS.WHITE,
			},
			options: [],
			callback: () => Boolean(state.outputs.external.active),
		},

		virtual_camera_active: {
			type: 'boolean',
			name: 'Output: Virtual Camera Active',
			description: 'Highlights while Virtual Camera is active.',
			defaultStyle: {
				bgcolor: COLORS.GREEN,
				color: COLORS.WHITE,
			},
			options: [],
			callback: () => Boolean(state.outputs.virtualCamera.active),
		},

		fullscreen_active: {
			type: 'boolean',
			name: 'Output: Fullscreen 1 / 2 Active',
			description: 'Highlights when Fullscreen 1 or Fullscreen 2 is active independently.',
			defaultStyle: {
				bgcolor: COLORS.GREEN,
				color: COLORS.WHITE,
			},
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
			],
			callback: (feedback) => {
				return String(feedback.options.output) === '2'
					? Boolean(state.outputs.fullscreen.output2)
					: Boolean(state.outputs.fullscreen.output1)
			},
		},

		audio_input_state: {
			type: 'boolean',
			name: 'Audio: Input Mute / Solo / AFV / Bus Routing',
			description: 'Highlights based on per-input audio flags or bus routing.',
			defaultStyle: {
				bgcolor: COLORS.GREEN,
				color: COLORS.WHITE,
			},
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input (UUID or 1-based slot)',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoices,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'condition',
					label: 'Condition',
					default: 'unmuted',
					choices: [
						{ id: 'unmuted', label: 'Audio On (Unmuted)' },
						{ id: 'muted', label: 'Muted' },
						{ id: 'solo', label: 'Solo Active' },
						{ id: 'afv', label: 'Audio Follow Video (AFV) Enabled' },
						{ id: 'bus_M', label: 'Routed to Master (M)' },
						{ id: 'bus_A', label: 'Routed to Bus A' },
						{ id: 'bus_B', label: 'Routed to Bus B' },
						{ id: 'bus_C', label: 'Routed to Bus C' },
						{ id: 'bus_D', label: 'Routed to Bus D' },
						{ id: 'bus_E', label: 'Routed to Bus E' },
						{ id: 'bus_F', label: 'Routed to Bus F' },
						{ id: 'bus_G', label: 'Routed to Bus G' },
					],
				},
			],
			callback: (feedback) => {
				const input = state.resolveInput(feedback.options.input, 0)
				if (!input) return false
				const cond = String(feedback.options.condition ?? 'unmuted')
				if (cond === 'muted') return Boolean(input.audio.muted)
				if (cond === 'unmuted') return !input.audio.muted && input.audio.hasAudio
				if (cond === 'solo') return Boolean(input.audio.solo)
				if (cond === 'afv') return Boolean(input.audio.autoMix)
				if (cond.startsWith('bus_')) {
					return state.inputRoutesToBus(input, cond.slice(4))
				}
				return false
			},
		},

		audio_bus_state: {
			type: 'boolean',
			name: 'Audio: Master / Bus A–G Mute or Solo',
			description: 'Highlights based on Master or Bus A–G mute or solo state.',
			defaultStyle: {
				bgcolor: COLORS.RED,
				color: COLORS.WHITE,
			},
			options: [
				{
					type: 'dropdown',
					id: 'bus',
					label: 'Audio Bus',
					default: 'Master',
					choices: AUDIO_BUS_CHOICES,
				},
				{
					type: 'dropdown',
					id: 'condition',
					label: 'Condition',
					default: 'muted',
					choices: [
						{ id: 'muted', label: 'Muted' },
						{ id: 'unmuted', label: 'Unmuted (On)' },
						{ id: 'solo', label: 'Solo Active (Buses A–G)' },
					],
				},
			],
			callback: (feedback) => {
				const key = String(feedback.options.bus ?? 'Master')
				const bus = state.audio[key]
				if (!bus) return false
				const cond = String(feedback.options.condition ?? 'muted')
				if (cond === 'muted') return Boolean(bus.muted)
				if (cond === 'unmuted') return !bus.muted
				if (cond === 'solo') return key !== 'Master' && Boolean(bus.solo)
				return false
			},
		},

		media_playing: {
			type: 'boolean',
			name: 'Media: Input Playing',
			description: 'Highlights while the selected media/playlist input is running.',
			defaultStyle: {
				bgcolor: COLORS.GREEN,
				color: COLORS.WHITE,
			},
			options: [
				{
					type: 'dropdown',
					id: 'input',
					label: 'Input (UUID or 1-based slot)',
					default: inputChoices[0]?.id ?? '1',
					choices: inputChoices,
					allowCustom: true,
				},
			],
			callback: (feedback) => {
				const input = state.resolveInput(feedback.options.input, 0)
				return Boolean(input?.playback?.playing)
			},
		},

		replay_state: {
			type: 'boolean',
			name: 'Instant Replay: Recording / Playing',
			description: 'Highlights when Instant Replay is recording or playing back.',
			defaultStyle: {
				bgcolor: COLORS.RED,
				color: COLORS.WHITE,
			},
			options: [
				{
					type: 'dropdown',
					id: 'condition',
					label: 'Condition',
					default: 'recording',
					choices: [
						{ id: 'recording', label: 'Replay Recording' },
						{ id: 'playing', label: 'Replay Playing (Any Channel)' },
						{ id: 'channel_a_playing', label: 'Channel A Playing' },
						{ id: 'channel_b_playing', label: 'Channel B Playing' },
					],
				},
			],
			callback: (feedback) => {
				switch (feedback.options.condition) {
					case 'playing':
						return state.replay.channels.some((c) => c.playing)
					case 'channel_a_playing':
						return Boolean(state.replay.channels[0]?.playing)
					case 'channel_b_playing':
						return Boolean(state.replay.channels[1]?.playing)
					default:
						return Boolean(state.replay.recording)
				}
			},
		},

		preflight_status: {
			type: 'boolean',
			name: 'Safety: Preflight Warning / Error Indicator',
			description: 'Highlights when OpenMix cached Preflight assessment reports warnings, errors, or stale status.',
			defaultStyle: {
				bgcolor: COLORS.AMBER,
				color: COLORS.BLACK,
			},
			options: [
				{
					type: 'dropdown',
					id: 'severity',
					label: 'Trigger Condition',
					default: 'warning_or_error',
					choices: [
						{ id: 'error', label: 'Error Only' },
						{ id: 'warning_or_error', label: 'Warning or Error' },
						{ id: 'stale_or_unchecked', label: 'Stale / Unchecked / Timed Out' },
					],
				},
			],
			callback: (feedback) => {
				const pf = state.preflight
				switch (feedback.options.severity) {
					case 'error':
						return pf.freshness === 'fresh' && pf.worstSeverity === 'error'
					case 'stale_or_unchecked':
						return pf.freshness !== 'fresh'
					default:
						return (
							pf.freshness === 'fresh' &&
							(pf.worstSeverity === 'warning' || pf.worstSeverity === 'error')
						)
				}
			},
		},
	}

	if (state.hasCapability('dual_canvas')) {
		feedbacks.dual_canvas_enabled = {
			type: 'boolean', name: 'Vertical canvas enabled', options: [],
			defaultStyle: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
			callback: () => state.outputs.dualCanvas.enabled,
		}
	}

	if (state.hasCapability('audio_auto_ducking')) {
		feedbacks.audio_ducking_enabled = {
			type: 'boolean', name: 'Audio: Auto-Ducking Enabled', options: [],
			defaultStyle: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
			callback: () => state.duckingEnabled,
		}
	}

	if (state.supportsAutoSwitch()) {
		feedbacks.auto_switch_enabled = {
			type: 'boolean',
			name: 'Auto-Switch: Armed',
			description: 'Lit while voice-activity auto-switching is armed (v1.5.0).',
			options: [],
			defaultStyle: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
			callback: () => state.autoSwitch.enabled,
		}
		feedbacks.auto_switch_override_active = {
			type: 'boolean',
			name: 'Auto-Switch: Manual Override Active',
			description: 'Lit while a manual operator switch holds the director back (v1.5.0).',
			options: [],
			defaultStyle: { bgcolor: COLORS.AMBER, color: COLORS.BLACK },
			callback: () => state.autoSwitch.status === 'ManualOverrideHold',
		}
	}

	if (state.supportsRundown()) {
		const cueChoices = state.getRundownCueChoices()
		feedbacks.rundown_state = {
			type: 'boolean',
			name: 'Rundown: Status (Running / Held / Auto-Advance / Overtime / Fault)',
			description: 'Highlights based on Live Show Rundown execution state (v1.2.0).',
			defaultStyle: {
				bgcolor: COLORS.GREEN,
				color: COLORS.WHITE,
			},
			options: [
				{
					type: 'dropdown',
					id: 'condition',
					label: 'Condition',
					default: 'running',
					choices: [
						{ id: 'running', label: 'Running' },
						{ id: 'held', label: 'Held' },
						{ id: 'active', label: 'Active (Running or Held)' },
						{ id: 'auto_advance', label: 'Auto-Advance Enabled' },
						{ id: 'overtime', label: 'Active Cue Overtime' },
						{ id: 'fault', label: 'Rundown Fault' },
					],
				},
			],
			callback: (feedback) => {
				const rd = state.rundown
				switch (feedback.options.condition) {
					case 'held':
						return rd.status === 'Held'
					case 'active':
						return rd.status === 'Running' || rd.status === 'Held'
					case 'auto_advance':
						return Boolean(rd.autoAdvanceEnabled)
					case 'overtime':
						return Boolean(rd.overtime)
					case 'fault':
						return Boolean(rd.fault)
					default:
						return rd.status === 'Running'
				}
			},
		}

		feedbacks.rundown_cue_state = {
			type: 'boolean',
			name: 'Rundown: Cue is Live / Next',
			description: 'Highlights when the chosen rundown cue is currently Live or armed Next (v1.2.0).',
			defaultStyle: {
				bgcolor: COLORS.RED,
				color: COLORS.WHITE,
			},
			options: [
				{
					type: 'dropdown',
					id: 'cue',
					label: 'Cue (UUID or 1-based number)',
					default: cueChoices[0]?.id ?? '',
					choices: cueChoices,
					allowCustom: true,
				},
				{
					type: 'dropdown',
					id: 'state',
					label: 'Cue State',
					default: 'live',
					choices: [
						{ id: 'live', label: 'Live (Active)' },
						{ id: 'next', label: 'Next (Armed)' },
					],
				},
			],
			callback: (feedback) => {
				const cue = state.resolveRundownCue(feedback.options.cue)
				if (!cue) return false
				return feedback.options.state === 'next'
					? state.rundown.nextCueId === cue.id
					: state.rundown.activeCueId === cue.id
			},
		}
	}

	if (state.hasCapability('live_captions')) {
		feedbacks.captions_active = {
			type: 'boolean', name: 'Captions: Active',
			description: 'Highlights while live captions are enabled.',
			defaultStyle: { bgcolor: COLORS.GREEN, color: COLORS.WHITE }, options: [],
			callback: () => state.captions.enabled,
		}
	}

	if (state.supportsMacros()) {
		const macroChoices = state.macros.list.map((m) => ({ id: m.id, label: m.name }))
		feedbacks.macro_running = {
			type: 'boolean',
			name: 'Macro: Running',
			description: 'Highlights while the selected macro (or any macro) is running.',
			defaultStyle: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
			options: [
				{
					type: 'dropdown',
					id: 'macro',
					label: 'Macro (blank = any)',
					default: '',
					choices: [{ id: '', label: 'Any Running Macro' }, ...macroChoices],
					allowCustom: true,
				},
			],
			callback: (feedback) => {
				const target = String(feedback.options.macro ?? '').trim()
				if (!target) return state.macros.runningIds.size > 0
				return state.macros.runningIds.has(target)
			},
		}
	}

	return feedbacks
}
