/**
 * Dynamic Companion variable definitions and value derivation from StudioState.
 */

import { AUX_BUS_TOKENS, OVERLAY_CHANNEL_CHOICES } from './constants.js'
import { computeMediaTiming, formatDurationMs, formatSignedMs } from './state.js'

/**
 * Returns Companion variable definitions, including optional v1.2.0 rundown variables
 * only when the server advertises the `rundown` capability.
 */
export function getVariableDefinitions(state) {
	const defs = [
		// Main aliases
		{ variableId: 'program_title', name: 'Main Program Input Title' },
		{ variableId: 'program_slot', name: 'Main Program Input Slot' },
		{ variableId: 'preview_title', name: 'Main Preview Input Title' },
		{ variableId: 'preview_slot', name: 'Main Preview Input Slot' },
	]

	for (let m = 1; m <= 4; m++) {
		defs.push(
			{ variableId: `mix${m}_program_title`, name: `Mix ${m} Program Input Title` },
			{ variableId: `mix${m}_program_slot`, name: `Mix ${m} Program Input Slot` },
			{ variableId: `mix${m}_preview_title`, name: `Mix ${m} Preview Input Title` },
			{ variableId: `mix${m}_preview_slot`, name: `Mix ${m} Preview Input Slot` },
		)
	}

	for (const { id: ch } of OVERLAY_CHANNEL_CHOICES) {
		defs.push(
			{ variableId: `overlay${ch}_title`, name: `Overlay ${ch} Active Input Title` },
			{ variableId: `overlay${ch}_state`, name: `Overlay ${ch} State` },
		)
	}

	defs.push(
		{ variableId: 'fade_to_black_active', name: 'Fade to Black Active' },
		{ variableId: 'recording_status', name: 'Recording Status' },
		{ variableId: 'recording_paused', name: 'Recording Paused' },
		{ variableId: 'recording_elapsed', name: 'Recording Elapsed Timer' },
		{ variableId: 'streaming_active_channels', name: 'Streaming Active Channels Count' },
	)

	for (let ch = 1; ch <= 3; ch++) {
		defs.push(
			{ variableId: `stream${ch}_status`, name: `Stream ${ch} Status` },
			{ variableId: `stream${ch}_elapsed`, name: `Stream ${ch} Elapsed Timer` },
		)
	}

	defs.push(
		{ variableId: 'iso_recorder_active', name: 'ISO Recorder Active' },
		{ variableId: 'external_active', name: 'External Output Active' },
		{ variableId: 'virtual_camera_active', name: 'Virtual Camera Active' },
		{ variableId: 'fullscreen1_active', name: 'Fullscreen 1 Active' },
		{ variableId: 'fullscreen2_active', name: 'Fullscreen 2 Active' },
		{ variableId: 'audio_master_volume', name: 'Master Audio Volume (0-100)' },
		{ variableId: 'audio_master_muted', name: 'Master Audio Muted' },
	)

	for (const letter of AUX_BUS_TOKENS) {
		const lower = letter.toLowerCase()
		defs.push(
			{ variableId: `audio_bus_${lower}_volume`, name: `Bus ${letter} Volume (0-100)` },
			{ variableId: `audio_bus_${lower}_muted`, name: `Bus ${letter} Muted` },
		)
	}

	defs.push(
		{ variableId: 'program_media_remaining', name: 'Program Media Remaining Time' },
		{ variableId: 'program_active_cue', name: 'Program Media Active Cue Label' },
		{ variableId: 'preflight_freshness', name: 'Preflight Assessment Freshness' },
		{ variableId: 'preflight_severity', name: 'Preflight Worst Severity' },
	)

	if (state.hasCapability('dual_canvas')) {
		defs.push(
			{ variableId: 'dual_canvas_enabled', name: 'Vertical canvas enabled' },
			{ variableId: 'dual_canvas_safe_area', name: 'Vertical safe area' },
			{ variableId: 'dual_canvas_program', name: 'Independent vertical input ID' },
		)
	}

	if (state.hasCapability('audio_auto_ducking')) {
		defs.push({ variableId: 'audio_ducking_enabled', name: 'Auto-Ducking enabled' })
	}
	if (state.hasCapability('broadcast_audio_dsp')) {
		defs.push({ variableId: 'audio_loudness_target_lufs', name: 'Loudness target (LUFS)' })
	}

	if (state.supportsAutoSwitch()) {
		defs.push(
			{ variableId: 'auto_switch_status', name: 'Auto-Switch Status (OFF/ARMED/ACTIVE/OVERRIDE/PAUSED)' },
			{ variableId: 'auto_switch_switches', name: 'Auto-Switch Camera Switches Performed' },
		)
	}

	if (state.supportsRundown()) {
		defs.push(
			{ variableId: 'rundown_status', name: 'Rundown Status (IDLE/RUN/HOLD)' },
			{ variableId: 'rundown_live_cue_title', name: 'Rundown Live Cue Title' },
			{ variableId: 'rundown_next_cue_title', name: 'Rundown Next Cue Title' },
			{ variableId: 'rundown_cue_elapsed', name: 'Rundown Active Cue Elapsed' },
			{ variableId: 'rundown_cue_remaining', name: 'Rundown Active Cue Remaining/Overrun' },
			{ variableId: 'rundown_show_elapsed', name: 'Rundown Show Elapsed' },
			{ variableId: 'rundown_show_variance', name: 'Rundown Show Over/Under Variance' },
		)
	}

	if (state.hasCapability('live_captions')) {
		defs.push(
			{ variableId: 'captions_enabled', name: 'Live captions enabled' },
			{ variableId: 'captions_live_text', name: 'Current live caption text' },
		)
	}

	if (state.supportsMacros()) {
		defs.push(
			{ variableId: 'macros_running_count', name: 'Currently running macros count' },
		)
	}

	return Object.fromEntries(defs.map(({ variableId, name }) => [variableId, { name }]))
}

/**
 * Computes current variable values map from StudioState.
 * The controller redacts these values before publishing them.
 */
export function computeVariableValues(state) {
	const values = {}

	for (let i = 0; i < 4; i++) {
		const mix = state.mixes[i]
		const pgm = mix.program ? state.inputsById.get(mix.program) ?? null : null
		const pvw = mix.preview ? state.inputsById.get(mix.preview) ?? null : null
		const m = i + 1
		values[`mix${m}_program_title`] = pgm ? pgm.title : ''
		values[`mix${m}_program_slot`] = pgm ? String(pgm.slot) : ''
		values[`mix${m}_preview_title`] = pvw ? pvw.title : ''
		values[`mix${m}_preview_slot`] = pvw ? String(pvw.slot) : ''
		if (i === 0) {
			values.program_title = values.mix1_program_title
			values.program_slot = values.mix1_program_slot
			values.preview_title = values.mix1_preview_title
			values.preview_slot = values.mix1_preview_slot
		}
	}

	for (let i = 0; i < state.overlays.length; i++) {
		const ov = state.overlays[i]
		const ovInput = ov.input ? state.inputsById.get(ov.input) ?? null : null
		const ch = i + 1
		values[`overlay${ch}_title`] = ov.active || ov.previewing ? (ovInput?.title ?? '') : ''
		values[`overlay${ch}_state`] = ov.state
	}

	values.fade_to_black_active = state.mixes[0].fadeToBlack ? 'true' : 'false'

	const rec = state.outputs.recording
	values.recording_status = !rec.active ? 'OFF' : rec.paused ? 'PAUSED' : 'REC'
	values.recording_paused = rec.paused ? 'true' : 'false'
	values.recording_elapsed = formatDurationMs(rec.elapsedMs, { alwaysHours: true })

	let activeStreamCount = 0
	for (let i = 0; i < 3; i++) {
		const ch = state.outputs.streaming.channels[i]
		if (ch.status.isActive) activeStreamCount++
		values[`stream${i + 1}_status`] = ch.status.label
		values[`stream${i + 1}_elapsed`] = formatDurationMs(ch.elapsedMs, { alwaysHours: true })
	}
	values.streaming_active_channels = String(activeStreamCount)

	values.iso_recorder_active = state.outputs.isoRecorder.active ? 'true' : 'false'
	values.external_active = state.outputs.external.active ? 'true' : 'false'
	values.virtual_camera_active = state.outputs.virtualCamera.active ? 'true' : 'false'
	values.fullscreen1_active = state.outputs.fullscreen.output1 ? 'true' : 'false'
	values.fullscreen2_active = state.outputs.fullscreen.output2 ? 'true' : 'false'

	values.audio_master_volume = String(Math.round(state.audio.Master.volume))
	values.audio_master_muted = state.audio.Master.muted ? 'true' : 'false'
	for (const letter of AUX_BUS_TOKENS) {
		const lower = letter.toLowerCase()
		values[`audio_bus_${lower}_volume`] = String(Math.round(state.audio[letter].volume))
		values[`audio_bus_${lower}_muted`] = state.audio[letter].muted ? 'true' : 'false'
	}

	const mainPgmInput = state.mixes[0].program ? state.inputsById.get(state.mixes[0].program) ?? null : null
	const mediaTiming = computeMediaTiming(mainPgmInput)
	values.program_media_remaining =
		mediaTiming.remainingMs !== null ? formatDurationMs(mediaTiming.remainingMs) : '--:--'
	values.program_active_cue = mediaTiming.activeCueLabel

	if (state.hasCapability('dual_canvas')) {
		values.dual_canvas_enabled = String(state.outputs.dualCanvas.enabled)
		values.dual_canvas_safe_area = state.outputs.dualCanvas.safeArea
		values.dual_canvas_program = state.outputs.dualCanvas.program
	}

	values.preflight_freshness = state.preflight.freshness
	values.preflight_severity = state.preflight.worstSeverity

	if (state.hasCapability('audio_auto_ducking')) values.audio_ducking_enabled = String(state.duckingEnabled)
	if (state.hasCapability('broadcast_audio_dsp')) values.audio_loudness_target_lufs = String(state.loudnessTarget)
	if (state.supportsAutoSwitch()) {
		const labels = {
			Disabled: 'OFF',
			Armed: 'ARMED',
			Active: 'ACTIVE',
			ManualOverrideHold: 'OVERRIDE',
			PausedByFtb: 'PAUSED',
			PausedByTransition: 'PAUSED',
		}
		values.auto_switch_status = labels[state.autoSwitch.status] ?? 'OFF'
		values.auto_switch_switches = String(state.autoSwitch.switches)
	}

	if (state.supportsRundown()) {
		const rd = state.rundown
		const statusLabel = rd.status === 'Running' ? 'RUN' : rd.status === 'Held' ? 'HOLD' : 'IDLE'
		const liveCue = rd.activeCueId ? rd.cues.find((c) => c.id === rd.activeCueId) ?? null : null
		const nextCue = rd.nextCueId ? rd.cues.find((c) => c.id === rd.nextCueId) ?? null : null

		values.rundown_status = statusLabel
		values.rundown_live_cue_title = liveCue ? liveCue.title : ''
		values.rundown_next_cue_title = nextCue ? nextCue.title : ''
		values.rundown_cue_elapsed = formatDurationMs(rd.cueElapsedMs)
		if (rd.cueRemainingMs === null) {
			values.rundown_cue_remaining = '--:--'
		} else if (rd.cueRemainingMs < 0) {
			values.rundown_cue_remaining = `+${formatDurationMs(Math.abs(rd.cueRemainingMs))}`
		} else {
			values.rundown_cue_remaining = formatDurationMs(rd.cueRemainingMs)
		}
		values.rundown_show_elapsed = formatDurationMs(rd.showElapsedMs, { alwaysHours: true })
		values.rundown_show_variance = formatSignedMs(rd.showVarianceMs)
	}

	if (state.hasCapability('live_captions')) {
		values.captions_enabled = String(state.captions.enabled)
		values.captions_live_text = state.captions.liveText
	}

	if (state.supportsMacros()) {
		values.macros_running_count = String(state.macros.runningIds.size)
	}

	return values
}
