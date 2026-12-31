/**
 * Companion API 2.x preset banks grouped by operator role (Spec 16 §4.3).
 * Returns `{ structure, presets }` for `this.setPresetDefinitions(structure, presets)`.
 */

import { AUX_BUS_TOKENS, COLORS, OVERLAY_CHANNEL_CHOICES, STINGER_EFFECTS } from './constants.js'

function simplePreset(name, style, downActions = [], feedbacks = []) {
	return {
		type: 'simple',
		name,
		style: {
			size: '14',
			color: COLORS.WHITE,
			bgcolor: COLORS.DARK_GRAY,
			...style,
		},
		steps: [
			{
				down: downActions,
				up: [],
			},
		],
		feedbacks,
	}
}

export function getPresetDefinitions(state) {
	const presets = {}
	const structure = []

	const addPreset = (id, def) => {
		presets[id] = def
		return id
	}

	// Build input list (use actual inputs, or 4 default slot placeholders when disconnected/empty)
	const rackInputs =
		state.inputs.length > 0
			? state.inputs.map((input) => ({ ...input, title: state.redactTitle(input.title) }))
			: [1, 2, 3, 4].map((slot) => ({ id: String(slot), slot, title: `Input ${slot}` }))

	// --- 1. Switcher PVW/PGM & Transitions ---
	const pvwIds = []
	const pgmIds = []
	for (const inp of rackInputs) {
		pvwIds.push(
			addPreset(
				`switcher_pvw_${inp.slot}`,
				simplePreset(
					`Preview ${inp.slot}: ${inp.title}`,
					{ text: `PVW ${inp.slot}\n${inp.title}`, bgcolor: COLORS.DARK_GRAY },
					[{ actionId: 'switcher_preview_input', options: { input: inp.id, mix: '0' } }],
					[
						{
							feedbackId: 'input_tally',
							options: { mix: '0', input: inp.id, state: 'preview' },
							style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
						},
					],
				),
			),
		)
		pgmIds.push(
			addPreset(
				`switcher_pgm_${inp.slot}`,
				simplePreset(
					`Program ${inp.slot}: ${inp.title}`,
					{ text: `PGM ${inp.slot}\n${inp.title}`, bgcolor: COLORS.DARK_GRAY },
					[{ actionId: 'switcher_cut_direct', options: { input: inp.id, mix: '0' } }],
					[
						{
							feedbackId: 'input_tally',
							options: { mix: '0', input: inp.id, state: 'program' },
							style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
						},
					],
				),
			),
		)
	}

	const transIds = [
		addPreset(
			'switcher_cut',
			simplePreset(
				'CUT',
				{ text: 'CUT', size: '18', bgcolor: COLORS.DARK_RED },
				[{ actionId: 'switcher_cut', options: { mix: '0', input: '' } }],
			),
		),
		addPreset(
			'switcher_fade',
			simplePreset(
				'FADE 500ms',
				{ text: 'FADE', size: '18', bgcolor: COLORS.DARK_BLUE },
				[{ actionId: 'switcher_transition', options: { effect: 'Fade', duration: 500, mix: '0', input: '' } }],
			),
		),
		...[1, 2, 3, 4].map((slot) =>
			addPreset(
				`switcher_transition_${slot}`,
				simplePreset(
					`Transition ${slot}`,
					{ text: `TRANS ${slot}`, size: '16', bgcolor: COLORS.MID_GRAY },
					[{ actionId: 'switcher_transition_slot', options: { slot: String(slot), mix: '0', input: '' } }],
				),
			),
		),
		addPreset(
			'switcher_reverse',
			simplePreset(
				'Reverse Transition',
				{ text: 'REV\nTRANS', bgcolor: COLORS.MID_GRAY },
				[{ actionId: 'switcher_reverse_transition', options: { mix: '0' } }],
			),
		),
		addPreset(
			'switcher_cancel',
			simplePreset(
				'Cancel Transition',
				{ text: 'CANCEL\nTRANS', bgcolor: COLORS.MID_GRAY },
				[{ actionId: 'switcher_cancel_transition', options: { mix: '0' } }],
			),
		),
	]

	structure.push({
		id: 'switcher',
		name: 'Switcher PVW/PGM & Transitions',
		groups: [
			{ id: 'switcher_pvw', name: 'Main Preview Bus', type: 'simple', presets: pvwIds },
			{ id: 'switcher_pgm', name: 'Main Program Bus (Cut Direct)', type: 'simple', presets: pgmIds },
			{ id: 'switcher_transitions', name: 'Transitions', type: 'simple', presets: transIds },
			{
				id: 'switcher_stingers',
				name: 'Stingers',
				type: 'simple',
				presets: STINGER_EFFECTS.map((effect, index) =>
					addPreset(
						'switcher_stinger_' + (index + 1),
						simplePreset('Stinger ' + (index + 1), { text: 'STINGER ' + (index + 1) }, [
							{ actionId: 'switcher_transition', options: { effect, duration: 0, mix: '0', input: '' } },
						]),
					),
				),
			},
		],
	})

	// --- 2. Overlays & FTB ---
	const ovIds = []
	for (const { id } of OVERLAY_CHANNEL_CHOICES) {
		const ch = Number(id)
		ovIds.push(
			addPreset(
				`overlay_${ch}_toggle`,
				simplePreset(
					`Overlay ${ch} Toggle`,
					{ text: `OVL ${ch}\n$(openmix:overlay${ch}_title)`, bgcolor: COLORS.DARK_GRAY },
					[{ actionId: 'overlay_control', options: { channel: String(ch), mode: 'toggle', input: '0' } }],
					[
						{
							feedbackId: 'overlay_state',
							options: { channel: String(ch), state: 'on_air', input: 'any' },
							style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
						},
						{
							feedbackId: 'overlay_state',
							options: { channel: String(ch), state: 'previewing', input: 'any' },
							style: { bgcolor: COLORS.AMBER, color: COLORS.BLACK },
						},
					],
				),
			),
			addPreset(
				`overlay_${ch}_out`,
				simplePreset(
					`Overlay ${ch} Out`,
					{ text: `OVL ${ch}\nOUT`, bgcolor: COLORS.MID_GRAY },
					[{ actionId: 'overlay_control', options: { channel: String(ch), mode: 'out', input: '0' } }],
				),
			),
		)
	}
	ovIds.push(
		addPreset(
			'overlay_all_off',
			simplePreset(
				'All Overlays Off',
				{ text: 'ALL OVL\nOFF', bgcolor: COLORS.DARK_RED },
				[{ actionId: 'overlay_all_off', options: { immediate: false } }],
			),
		),
		addPreset(
			'switcher_ftb',
			simplePreset(
				'Fade to Black',
				{ text: 'FTB', size: '18', bgcolor: COLORS.BLACK },
				[{ actionId: 'switcher_fade_to_black', options: { duration: 0 } }],
				[
					{
						feedbackId: 'fade_to_black',
						options: {},
						style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
					},
				],
			),
		),
	)

	structure.push({
		id: 'overlays_ftb',
		name: 'Overlays & FTB',
		groups: [{ id: 'overlays_main', name: 'Overlays 1–8 & Fade to Black', type: 'simple', presets: ovIds }],
	})

	// --- 3. Audio Mixer ---
	const busAudioIds = [
		addPreset(
			'audio_master_mute',
			simplePreset(
				'Master Audio Mute',
				{ text: 'MASTER\n$(openmix:audio_master_volume)%', bgcolor: COLORS.DARK_GREEN },
				[{ actionId: 'audio_bus_mute', options: { bus: 'Master', mode: 'toggle' } }],
				[
					{
						feedbackId: 'audio_bus_state',
						options: { bus: 'Master', condition: 'muted' },
						style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
					},
				],
			),
		),
		addPreset(
			'audio_master_vol_up',
			simplePreset(
				'Master Volume +5',
				{ text: 'MASTER\nVOL +5', bgcolor: COLORS.MID_GRAY },
				[{ actionId: 'audio_bus_volume', options: { bus: 'Master', mode: 'increase', amount: 5 } }],
			),
		),
		addPreset(
			'audio_master_vol_down',
			simplePreset(
				'Master Volume -5',
				{ text: 'MASTER\nVOL -5', bgcolor: COLORS.MID_GRAY },
				[{ actionId: 'audio_bus_volume', options: { bus: 'Master', mode: 'decrease', amount: 5 } }],
			),
		),
		...AUX_BUS_TOKENS.map((letter) =>
			addPreset(
				`audio_bus_${letter.toLowerCase()}_mute`,
				simplePreset(
					`Bus ${letter} Mute`,
					{ text: `BUS ${letter}\n$(openmix:audio_bus_${letter.toLowerCase()}_volume)%`, bgcolor: COLORS.DARK_GREEN },
					[{ actionId: 'audio_bus_mute', options: { bus: letter, mode: 'toggle' } }],
					[
						{
							feedbackId: 'audio_bus_state',
							options: { bus: letter, condition: 'muted' },
							style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
						},
					],
				),
			),
		),
	]

	const inputAudioIds = rackInputs.map((inp) =>
		addPreset(
			`audio_input_mute_${inp.slot}`,
			simplePreset(
				`Audio Mute: ${inp.title}`,
				{ text: `AUD ${inp.slot}\n${inp.title}`, bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'audio_input_mute', options: { input: inp.id, mode: 'toggle' } }],
				[
					{
						feedbackId: 'audio_input_state',
						options: { input: inp.id, condition: 'unmuted' },
						style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
					},
					{
						feedbackId: 'audio_input_state',
						options: { input: inp.id, condition: 'muted' },
						style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
					},
				],
			),
		),
	)

	structure.push({
		id: 'audio',
		name: 'Audio Mixer',
		groups: [
			{ id: 'audio_buses', name: 'Master & Buses A–G', type: 'simple', presets: busAudioIds },
			{ id: 'audio_inputs', name: 'Input Audio Mute', type: 'simple', presets: inputAudioIds },
		],
	})

	// --- 4. Outputs & ISO/Safety ---
	const outputIds = [
		addPreset(
			'output_rec_toggle',
			simplePreset(
				'Recording Start/Stop',
				{ text: 'REC\n$(openmix:recording_elapsed)', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'output_recording', options: { mode: 'toggle' } }],
				[
					{
						feedbackId: 'recording_state',
						options: { mode: 'recording_unpaused' },
						style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
					},
					{
						feedbackId: 'recording_state',
						options: { mode: 'paused' },
						style: { bgcolor: COLORS.AMBER, color: COLORS.BLACK },
					},
				],
			),
		),
		addPreset(
			'output_rec_pause',
			simplePreset(
				'Recording Pause/Resume',
				{ text: 'REC\nPAUSE', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'output_recording_pause', options: { mode: 'toggle' } }],
				[
					{
						feedbackId: 'recording_state',
						options: { mode: 'paused' },
						style: { bgcolor: COLORS.AMBER, color: COLORS.BLACK },
					},
				],
			),
		),
		addPreset(
			'output_stream_all',
			simplePreset(
				'Stream All Toggle',
				{ text: 'STREAM\nALL', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'output_streaming', options: { channel: 'all', mode: 'toggle' } }],
				[
					{
						feedbackId: 'streaming_state',
						options: { channel: 'any', match: 'active' },
						style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
					},
				],
			),
		),
		...[1, 2, 3].map((ch) =>
			addPreset(
				`output_stream_${ch}`,
				simplePreset(
					`Stream ${ch} Toggle`,
					{ text: `STRM ${ch}\n$(openmix:stream${ch}_status)`, bgcolor: COLORS.DARK_GRAY },
					[{ actionId: 'output_streaming', options: { channel: String(ch), mode: 'toggle' } }],
					[
						{
							feedbackId: 'streaming_state',
							options: { channel: String(ch), match: 'active' },
							style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
						},
					],
				),
			),
		),
		addPreset(
			'output_iso',
			simplePreset(
				'ISO Recorder (MultiCorder)',
				{ text: 'ISO\nREC', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'output_iso_recorder', options: { mode: 'toggle' } }],
				[
					{
						feedbackId: 'iso_recorder_active',
						options: {},
						style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
					},
				],
			),
		),
		addPreset(
			'output_external',
			simplePreset(
				'External Output',
				{ text: 'EXT\nOUT', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'output_external', options: { mode: 'toggle' } }],
				[
					{
						feedbackId: 'external_output_active',
						options: {},
						style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
					},
				],
			),
		),
		addPreset(
			'output_vcam',
			simplePreset(
				'Virtual Camera',
				{ text: 'VCAM', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'output_virtual_camera', options: { mode: 'toggle' } }],
				[
					{
						feedbackId: 'virtual_camera_active',
						options: {},
						style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
					},
				],
			),
		),
		addPreset(
			'output_fs1',
			simplePreset(
				'Fullscreen 1',
				{ text: 'FS 1', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'output_fullscreen', options: { output: '1', mode: 'toggle' } }],
				[
					{
						feedbackId: 'fullscreen_active',
						options: { output: '1' },
						style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
					},
				],
			),
		),
		addPreset(
			'output_fs2',
			simplePreset(
				'Fullscreen 2',
				{ text: 'FS 2', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'output_fullscreen', options: { output: '2', mode: 'toggle' } }],
				[
					{
						feedbackId: 'fullscreen_active',
						options: { output: '2' },
						style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
					},
				],
			),
		),
		addPreset(
			'safety_preflight',
			simplePreset(
				'Preflight Readiness Indicator',
				{ text: 'PREFLIGHT\n$(openmix:preflight_severity)', bgcolor: COLORS.DARK_GREEN },
				[],
				[
					{
						feedbackId: 'preflight_status',
						options: { severity: 'warning_or_error' },
						style: { bgcolor: COLORS.AMBER, color: COLORS.BLACK },
					},
					{
						feedbackId: 'preflight_status',
						options: { severity: 'error' },
						style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
					},
				],
			),
		),
	]

	if (state.hasCapability('dual_canvas')) {
		outputIds.push(addPreset('dual_canvas_toggle', simplePreset(
			'Toggle vertical canvas', { text: '9:16\n$(openmix:dual_canvas_safe_area)' },
			[{ actionId: 'dual_canvas_toggle', options: {} }],
			[{ feedbackId: 'dual_canvas_enabled', options: {}, style: { bgcolor: COLORS.GREEN } }],
		)))
		for (const guide of ['None', 'Reels', 'TikTok', 'Shorts', 'Broadcast9x16']) {
			outputIds.push(addPreset('dual_canvas_' + guide, simplePreset(
				'Vertical safe area ' + guide, { text: '9:16\n' + guide },
				[{ actionId: 'dual_canvas_safe_area', options: { guide } }],
			)))
		}
		for (const input of rackInputs) {
			outputIds.push(addPreset('dual_canvas_program_' + input.slot, simplePreset(
				'Vertical program ' + input.title, { text: '9:16 ' + input.slot + '\n' + input.title },
				[{ actionId: 'dual_canvas_program', options: { input: input.id } }],
			)))
		}
	}

	structure.push({
		id: 'outputs',
		name: 'Outputs & ISO/Safety',
		groups: [{ id: 'outputs_main', name: 'Outputs & Preflight', type: 'simple', presets: outputIds }],
	})

	if (state.hasCapability('live_captions')) {
		const captionIds = [
			addPreset('captions_toggle', simplePreset('Toggle Live Captions',
				{ text: 'CC\nTOGGLE', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'captions_toggle', options: {} }],
				[{ feedbackId: 'captions_active', options: {}, style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE } }],
			)),
			addPreset('captions_clear', simplePreset('Clear Live Captions',
				{ text: 'CC\nCLEAR', bgcolor: COLORS.MID_GRAY },
				[{ actionId: 'captions_clear', options: {} }],
			)),
		]
		structure.push({ id: 'captions', name: 'Live Captions', groups: [{ id: 'captions_main', name: 'Live Caption Controls', type: 'simple', presets: captionIds }] })
	}

	// --- 5. Media & Cues ---
	const mediaIds = [
		addPreset(
			'media_play_pause_pgm',
			simplePreset(
				'Program Media Play/Pause',
				{ text: 'PLAY/PAUSE\n$(openmix:program_media_remaining)', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'media_transport', options: { input: '-1', action: 'PlayPause' } }],
				[
					{
						feedbackId: 'media_playing',
						options: { input: '-1' },
						style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
					},
				],
			),
		),
		addPreset(
			'media_restart_pgm',
			simplePreset(
				'Program Media Restart',
				{ text: 'RESTART\nPGM', bgcolor: COLORS.MID_GRAY },
				[{ actionId: 'media_transport', options: { input: '-1', action: 'Restart' } }],
			),
		),
		addPreset(
			'media_playlist_prev',
			simplePreset(
				'Playlist Previous Item',
				{ text: 'PREV\nITEM', bgcolor: COLORS.MID_GRAY },
				[{ actionId: 'media_playlist_nav', options: { input: '-1', direction: 'PreviousItem' } }],
			),
		),
		addPreset(
			'media_playlist_next',
			simplePreset(
				'Playlist Next Item',
				{ text: 'NEXT\nITEM', bgcolor: COLORS.MID_GRAY },
				[{ actionId: 'media_playlist_nav', options: { input: '-1', direction: 'NextItem' } }],
			),
		),
	]

	if (state.supportsMediaCues()) {
		mediaIds.push(
			addPreset(
				'media_cue_prev',
				simplePreset(
					'Previous Media Cue',
					{ text: 'PREV\nCUE', bgcolor: COLORS.DARK_BLUE },
					[{ actionId: 'media_cue_step', options: { input: '-1', direction: 'PreviousCue' } }],
				),
			),
			addPreset(
				'media_cue_next',
				simplePreset(
					'Next Media Cue',
					{ text: 'NEXT\nCUE', bgcolor: COLORS.DARK_BLUE },
					[{ actionId: 'media_cue_step', options: { input: '-1', direction: 'NextCue' } }],
				),
			),
		)
	}

	structure.push({
		id: 'media',
		name: 'Media & Cues',
		groups: [{ id: 'media_main', name: 'Media Transport & Cues', type: 'simple', presets: mediaIds }],
	})

	// Broadcast audio (v1.6.0)
	const broadcastIds = []
	if (state.hasCapability('audio_auto_ducking')) {
		broadcastIds.push(addPreset('audio_ducking_toggle', simplePreset('Toggle Auto-Ducking',
			{ text: 'DUCK' }, [{ actionId: 'audio_ducking_toggle', options: {} }],
			[{ feedbackId: 'audio_ducking_enabled', options: {}, style: { bgcolor: COLORS.GREEN } }])))
		for (const enabled of ['true', 'false']) {
			const label = enabled === 'true' ? 'ON' : 'OFF'
			broadcastIds.push(addPreset('audio_ducking_' + label.toLowerCase(), simplePreset('Ducking ' + label,
				{ text: 'DUCK\n' + label }, [{ actionId: 'audio_ducking_set_enabled', options: { enabled } }])))
		}
	}
	if (state.hasCapability('broadcast_audio_dsp')) {
		broadcastIds.push(addPreset('audio_reset_loudness', simplePreset('Reset Loudness',
			{ text: 'RESET\nLUFS' }, [{ actionId: 'audio_reset_loudness', options: {} }])))
		for (const preset of ['MasterEbuR128', 'MasterStreaming14']) {
			broadcastIds.push(addPreset('audio_dsp_' + preset, simplePreset(preset,
				{ text: preset === 'MasterEbuR128' ? 'MASTER\nEBU' : 'MASTER\n-14' },
				[{ actionId: 'audio_dsp_apply_preset', options: { target: 'bus:M', preset } }])))
		}
	}
	if (broadcastIds.length) structure.push({
		id: 'broadcast_audio', name: 'Broadcast Audio',
		groups: [{ id: 'audio_dsp', name: 'Ducking & Loudness', type: 'simple', presets: broadcastIds }],
	})

	// --- Voice-Activity Auto-Switching (v1.5.0 capability-gated) ---
	if (state.supportsAutoSwitch()) {
		const autoIds = [
			addPreset(
				'auto_switch_toggle',
				simplePreset(
					'Auto-Switch Arm / Disarm',
					{ text: 'AUTO\n$(openmix:auto_switch_status)', size: '16', bgcolor: COLORS.DARK_GRAY },
					[{ actionId: 'auto_switch_toggle', options: {} }],
					[
						{
							feedbackId: 'auto_switch_enabled',
							options: {},
							style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
						},
						{
							feedbackId: 'auto_switch_override_active',
							options: {},
							style: { bgcolor: COLORS.AMBER, color: COLORS.BLACK },
						},
					],
				),
			),
			addPreset(
				'auto_switch_resume',
				simplePreset(
					'Auto-Switch Resume',
					{ text: 'AUTO\nRESUME', size: '16', bgcolor: COLORS.DARK_BLUE },
					[{ actionId: 'auto_switch_resume', options: {} }],
					[
						{
							feedbackId: 'auto_switch_override_active',
							options: {},
							style: { bgcolor: COLORS.AMBER, color: COLORS.BLACK },
						},
					],
				),
			),
			addPreset(
				'auto_switch_on',
				simplePreset(
					'Auto-Switch Arm',
					{ text: 'AUTO\nON', bgcolor: COLORS.DARK_GREEN },
					[{ actionId: 'auto_switch_set_enabled', options: { enabled: 'true' } }],
				),
			),
			addPreset(
				'auto_switch_off',
				simplePreset(
					'Auto-Switch Disarm',
					{ text: 'AUTO\nOFF', bgcolor: COLORS.DARK_RED },
					[{ actionId: 'auto_switch_set_enabled', options: { enabled: 'false' } }],
				),
			),
			addPreset(
				'auto_switch_counter',
				simplePreset(
					'Auto-Switch Counter',
					{ text: 'SWITCHES\n$(openmix:auto_switch_switches)', bgcolor: COLORS.BLACK },
				),
			),
		]
		structure.push({
			id: 'auto_switch',
			name: 'Voice Auto-Switch',
			groups: [{ id: 'auto_switch_main', name: 'Voice Auto-Switch Controls', type: 'simple', presets: autoIds }],
		})
	}

	// --- 6. Live Show Rundown (v1.2.0 capability-gated) ---
	if (state.supportsRundown()) {
		const rundownControlIds = [
			addPreset(
				'rundown_go',
				simplePreset(
					'Rundown GO',
					{ text: 'GO\n$(openmix:rundown_next_cue_title)', size: '16', bgcolor: COLORS.DARK_GREEN },
					[{ actionId: 'rundown_go', options: {} }],
					[
						{
							feedbackId: 'rundown_state',
							options: { condition: 'running' },
							style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
						},
						{
							feedbackId: 'rundown_state',
							options: { condition: 'fault' },
							style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
						},
					],
				),
			),
			addPreset(
				'rundown_hold',
				simplePreset(
					'Rundown HOLD',
					{ text: 'HOLD\n$(openmix:rundown_status)', size: '16', bgcolor: COLORS.DARK_GRAY },
					[{ actionId: 'rundown_hold', options: { mode: 'RundownHold' } }],
					[
						{
							feedbackId: 'rundown_state',
							options: { condition: 'held' },
							style: { bgcolor: COLORS.AMBER, color: COLORS.BLACK },
						},
					],
				),
			),
			addPreset(
				'rundown_skip',
				simplePreset(
					'Rundown SKIP Next',
					{ text: 'SKIP\nNEXT', size: '16', bgcolor: COLORS.MID_GRAY },
					[{ actionId: 'rundown_skip', options: { cue: '' } }],
				),
			),
			addPreset(
				'rundown_auto_advance',
				simplePreset(
					'Rundown Auto-Advance',
					{ text: 'AUTO\nADV', size: '16', bgcolor: COLORS.DARK_GRAY },
					[{ actionId: 'rundown_auto_advance', options: { mode: 'RundownAutoAdvance' } }],
					[
						{
							feedbackId: 'rundown_state',
							options: { condition: 'auto_advance' },
							style: { bgcolor: COLORS.BLUE, color: COLORS.WHITE },
						},
					],
				),
			),
			addPreset(
				'rundown_stop',
				simplePreset(
					'Rundown Stop / Disarm',
					{ text: 'STOP\nDISARM', size: '14', bgcolor: COLORS.DARK_RED },
					[{ actionId: 'rundown_stop', options: {} }],
				),
			),
			addPreset(
				'rundown_timer_display',
				simplePreset(
					'Rundown Cue & Show Timer',
					{
						text: '$(openmix:rundown_cue_remaining)\nVAR $(openmix:rundown_show_variance)',
						size: '14',
						bgcolor: COLORS.BLACK,
					},
					[],
					[
						{
							feedbackId: 'rundown_state',
							options: { condition: 'overtime' },
							style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
						},
					],
				),
			),
		]

		const rundownCueIds = state.rundown.cues.map((cue, idx) => {
			const title = state.redactTitle(cue.title)
			return addPreset(
				`rundown_cue_${idx + 1}`,
				simplePreset(
					`Cue ${idx + 1}: ${title}`,
					{ text: `C${idx + 1}\n${title}`, bgcolor: COLORS.DARK_GRAY },
					[{ actionId: 'rundown_select_next', options: { cue: cue.id } }],
					[
						{
							feedbackId: 'rundown_cue_state',
							options: { cue: cue.id, state: 'live' },
							style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
						},
						{
							feedbackId: 'rundown_cue_state',
							options: { cue: cue.id, state: 'next' },
							style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
						},
					],
				),
			)
		})

		const groups = [
			{ id: 'rundown_controls', name: 'Show Transport & Timers', type: 'simple', presets: rundownControlIds },
		]
		if (rundownCueIds.length > 0) {
			groups.push({ id: 'rundown_cues', name: 'Cues (Arm Next)', type: 'simple', presets: rundownCueIds })
		}
		structure.push({
			id: 'rundown',
			name: 'Live Show Rundown',
			groups,
		})
	}

	// --- 7. Instant Replay ---
	const replayIds = [
		addPreset(
			'replay_rec',
			simplePreset(
				'Replay Record Toggle',
				{ text: 'REPLAY\nREC', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'replay_recording', options: { mode: 'ReplayToggleRecording' } }],
				[
					{
						feedbackId: 'replay_state',
						options: { condition: 'recording' },
						style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
					},
				],
			),
		),
		addPreset(
			'replay_mark_in',
			simplePreset(
				'Replay Mark In',
				{ text: 'MARK\nIN', bgcolor: COLORS.DARK_BLUE },
				[{ actionId: 'replay_mark', options: { action: 'ReplayMarkIn', seconds: 0 } }],
			),
		),
		addPreset(
			'replay_mark_out',
			simplePreset(
				'Replay Mark Out',
				{ text: 'MARK\nOUT', bgcolor: COLORS.DARK_BLUE },
				[{ actionId: 'replay_mark', options: { action: 'ReplayMarkOut', seconds: 0 } }],
			),
		),
		addPreset(
			'replay_mark_last',
			simplePreset(
				'Replay Quick Mark',
				{ text: 'QUICK\nMARK', bgcolor: COLORS.BLUE },
				[{ actionId: 'replay_mark', options: { action: 'ReplayMarkInOut', seconds: 0 } }],
			),
		),
		addPreset(
			'replay_play_pause',
			simplePreset(
				'Replay Play/Pause',
				{ text: 'REPLAY\nPLAY', bgcolor: COLORS.DARK_GRAY },
				[{ actionId: 'replay_transport', options: { action: 'ReplayPlayPause' } }],
				[
					{
						feedbackId: 'replay_state',
						options: { condition: 'playing' },
						style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
					},
				],
			),
		),
		addPreset(
			'replay_play_last_air',
			simplePreset(
				'Replay Play Last To Air',
				{ text: 'LAST\nTO AIR', bgcolor: COLORS.DARK_RED },
				[{ actionId: 'replay_play_events', options: { action: 'ReplayPlayLastEventToOutput', index: 1 } }],
			),
		),
		addPreset(
			'replay_to_air',
			simplePreset(
				'Replay To Air',
				{ text: 'REPLAY\nTO AIR', bgcolor: COLORS.DARK_RED },
				[{ actionId: 'replay_transport', options: { action: 'ReplayTransitionToAir' } }],
			),
		),
		addPreset(
			'replay_return_live',
			simplePreset(
				'Replay Return to Live',
				{ text: 'RETURN\nLIVE', bgcolor: COLORS.DARK_GREEN },
				[{ actionId: 'replay_transport', options: { action: 'ReplayReturnToLive' } }],
			),
		),
		...[1, 2, 3, 4].map((cam) =>
			addPreset(
				`replay_cam_${cam}`,
				simplePreset(
					`Replay Camera ${cam}`,
					{ text: `RPL\nCAM ${cam}`, bgcolor: COLORS.MID_GRAY },
					[{ actionId: 'replay_select_camera', options: { camera: String(cam) } }],
				),
			),
		),
		...['A', 'B'].map((ch) =>
			addPreset(
				`replay_ch_${ch.toLowerCase()}`,
				simplePreset(
					`Replay Channel ${ch}`,
					{ text: `REPLAY\nCH ${ch}`, bgcolor: COLORS.PURPLE },
					[{ actionId: 'replay_select_channel', options: { channel: ch } }],
				),
			),
		),
	]

	structure.push({
		id: 'replay',
		name: 'Instant Replay',
		groups: [{ id: 'replay_main', name: 'Instant Replay Controls', type: 'simple', presets: replayIds }],
	})

	if (state.supportsMacros()) {
		const macroIds = [
			addPreset(
				'macro_stop_all',
				simplePreset(
					'Macro: Stop All',
					{ text: 'STOP ALL\nMACROS', bgcolor: COLORS.DARK_RED },
					[{ actionId: 'macro_stop_all', options: {} }],
					[
						{
							feedbackId: 'macro_running',
							options: { macro: '' },
							style: { bgcolor: COLORS.RED, color: COLORS.WHITE },
						},
					],
				),
			),
			...state.macros.list.map((m) =>
				addPreset(
					`macro_run_${m.id}`,
					simplePreset(
						`Macro: ${m.name}`,
						{ text: m.name, bgcolor: COLORS.DARK_GRAY },
						[{ actionId: 'macro_run', options: { macro: m.id } }],
						[
							{
								feedbackId: 'macro_running',
								options: { macro: m.id },
								style: { bgcolor: COLORS.GREEN, color: COLORS.WHITE },
							},
						],
					),
				),
			),
		]
		structure.push({
			id: 'macros',
			name: 'Macros',
			groups: [{ id: 'macros_main', name: 'Saved Macros', type: 'simple', presets: macroIds }],
		})
	}

	return { structure, presets }
}
