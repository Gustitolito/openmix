import assert from 'node:assert/strict'
import test from 'node:test'

import { STATUS } from '../src/constants.js'
import { OpenMixController } from '../src/controller.js'
import {
	CUE_1_ID,
	CUE_2_ID,
	INPUT_1_ID,
	INPUT_2_ID,
	INPUT_3_ID,
	MockOpenMixStudio,
	TestCompanionHost,
	createBaseCapabilities,
} from './mock-studio.js'

async function waitUntil(predicate, timeoutMs = 1500) {
	const deadline = Date.now() + timeoutMs
	while (Date.now() < deadline) {
		if (predicate()) return
		await new Promise((resolve) => setTimeout(resolve, 10))
	}
	assert.ok(predicate(), `Condition not met within ${timeoutMs} ms`)
}

test('full state seeding, TCP tally/activator updates, HTTP reconciliation, feedbacks, presets, and variables', async (t) => {
	const studio = new MockOpenMixStudio({ capabilities: [...createBaseCapabilities(), 'dual_canvas', 'live_captions'] })
	studio.snapshot.captions = { config: { enabled: true }, runtime: { active_lines: ['Live', 'text'] } }
	studio.snapshot.outputs.dual_canvas = { enabled: true, safe_area: 'Reels', program_input: INPUT_1_ID }
	await studio.start()
	t.after(() => studio.stop())

	const host = new TestCompanionHost()
	const controller = new OpenMixController(host, {
		refreshDebounceMs: 25,
		idlePollIntervalMs: 5000,
	})
	t.after(() => controller.destroy())

	await controller.configure({
		host: '127.0.0.1',
		httpPort: studio.httpPort,
		tcpPort: studio.tcpPort,
		authMode: 'none',
	})

	assert.equal(host.currentStatus, STATUS.Ok)
	assert.equal(host.evalFeedback('captions_active', {}), true)
	assert.equal(host.variableValues.captions_enabled, 'true')
	assert.equal(host.variableValues.captions_live_text, 'Live text')
	for (const id of ['captions_toggle', 'captions_clear', 'captions_set_enabled', 'captions_push_text']) {
		assert.ok(host.actions[id])
	}
	assert.equal(host.presets.captions_toggle.steps[0].down[0].actionId, 'captions_toggle')
	assert.equal(host.evalFeedback('dual_canvas_enabled', {}), true)
	assert.equal(host.variableValues.dual_canvas_safe_area, 'Reels')
	assert.equal(host.variableValues.dual_canvas_program, INPUT_1_ID)
	for (const id of ['dual_canvas_toggle', 'dual_canvas_safe_area', 'dual_canvas_program']) {
		assert.ok(host.actions[id])
	}
	assert.equal(host.presets.dual_canvas_Reels.steps[0].down[0].options.guide, 'Reels')

	// Main & Mix 2 tally (by UUID and by 1-based slot)
	assert.equal(host.evalFeedback('input_tally', { mix: '0', input: INPUT_1_ID, state: 'program' }), true)
	assert.equal(host.evalFeedback('input_tally', { mix: '0', input: '1', state: 'program' }), true)
	assert.equal(host.evalFeedback('input_tally', { mix: '0', input: INPUT_2_ID, state: 'preview' }), true)
	assert.equal(host.evalFeedback('input_tally', { mix: '1', input: INPUT_2_ID, state: 'program' }), true)
	assert.equal(host.evalFeedback('input_tally', { mix: '1', input: INPUT_1_ID, state: 'preview' }), true)

	// Overlay 1 On-Air & Overlay 2 Previewing
	assert.equal(host.evalFeedback('overlay_state', { channel: '1', state: 'on_air', input: INPUT_3_ID }), true)
	assert.equal(host.evalFeedback('overlay_state', { channel: '2', state: 'previewing', input: INPUT_2_ID }), true)
	assert.equal(host.evalFeedback('overlay_state', { channel: '2', state: 'on_air', input: 'any' }), false)

	// Rich HTTP-only fields: Recording paused, per-channel Streaming 1–3, Fullscreen 1 vs 2, Virtual Camera, Replay, Preflight
	assert.equal(host.evalFeedback('recording_state', { mode: 'active' }), true)
	assert.equal(host.evalFeedback('recording_state', { mode: 'paused' }), true)
	assert.equal(host.evalFeedback('recording_state', { mode: 'recording_unpaused' }), false)

	assert.equal(host.evalFeedback('streaming_state', { channel: 'any', match: 'active' }), true)
	assert.equal(host.evalFeedback('streaming_state', { channel: '1', match: 'live' }), true)
	assert.equal(host.evalFeedback('streaming_state', { channel: '2', match: 'active' }), true)
	assert.equal(host.evalFeedback('streaming_state', { channel: '2', match: 'live' }), false)
	assert.equal(host.evalFeedback('streaming_state', { channel: '3', match: 'error' }), true)

	assert.equal(host.evalFeedback('iso_recorder_active'), true)
	assert.equal(host.evalFeedback('external_output_active'), false)
	assert.equal(host.evalFeedback('virtual_camera_active'), true)
	assert.equal(host.evalFeedback('fullscreen_active', { output: '1' }), true)
	assert.equal(host.evalFeedback('fullscreen_active', { output: '2' }), false)

	// Audio input & bus feedbacks
	assert.equal(host.evalFeedback('audio_input_state', { input: INPUT_1_ID, condition: 'unmuted' }), true)
	assert.equal(host.evalFeedback('audio_input_state', { input: INPUT_1_ID, condition: 'afv' }), true)
	assert.equal(host.evalFeedback('audio_input_state', { input: INPUT_1_ID, condition: 'bus_A' }), true)
	assert.equal(host.evalFeedback('audio_input_state', { input: INPUT_1_ID, condition: 'bus_B' }), false)
	assert.equal(host.evalFeedback('audio_input_state', { input: INPUT_2_ID, condition: 'muted' }), true)
	assert.equal(host.evalFeedback('audio_input_state', { input: INPUT_2_ID, condition: 'solo' }), true)
	assert.equal(host.evalFeedback('audio_bus_state', { bus: 'Master', condition: 'unmuted' }), true)
	assert.equal(host.evalFeedback('audio_bus_state', { bus: 'A', condition: 'muted' }), true)
	assert.equal(host.evalFeedback('audio_bus_state', { bus: 'A', condition: 'solo' }), true)

	// Media, Replay, Preflight
	assert.equal(host.evalFeedback('media_playing', { input: INPUT_2_ID }), true)
	assert.equal(host.evalFeedback('replay_state', { condition: 'recording' }), true)
	assert.equal(host.evalFeedback('replay_state', { condition: 'channel_a_playing' }), true)
	assert.equal(host.evalFeedback('replay_state', { condition: 'channel_b_playing' }), false)
	assert.equal(host.evalFeedback('preflight_status', { severity: 'warning_or_error' }), true)
	assert.equal(host.evalFeedback('preflight_status', { severity: 'error' }), false)

	// v1.2.0 Rundown feedbacks & variables
	assert.equal(host.evalFeedback('rundown_state', { condition: 'running' }), true)
	assert.equal(host.evalFeedback('rundown_state', { condition: 'auto_advance' }), true)
	assert.equal(host.evalFeedback('rundown_cue_state', { cue: CUE_1_ID, state: 'live' }), true)
	assert.equal(host.evalFeedback('rundown_cue_state', { cue: CUE_2_ID, state: 'next' }), true)

	assert.equal(host.variableValues.program_title, 'Camera 1')
	assert.equal(host.variableValues.preview_title, 'Intro Video')
	assert.equal(host.variableValues.overlay1_title, 'Lower Third')
	assert.equal(host.variableValues.recording_status, 'PAUSED')
	assert.equal(host.variableValues.recording_elapsed, '00:02:05')
	assert.equal(host.variableValues.stream1_status, 'LIVE')
	assert.equal(host.variableValues.stream1_elapsed, '01:01:01')
	assert.equal(host.variableValues.audio_master_volume, '90')
	assert.equal(host.variableValues.audio_bus_a_volume, '75')
	assert.equal(host.variableValues.preflight_freshness, 'fresh')
	assert.equal(host.variableValues.preflight_severity, 'warning')
	assert.equal(host.variableValues.rundown_status, 'RUN')
	assert.equal(host.variableValues.rundown_live_cue_title, 'Opening')
	assert.equal(host.variableValues.rundown_next_cue_title, 'Top Story')
	assert.equal(host.variableValues.rundown_cue_elapsed, '00:45')
	assert.equal(host.variableValues.rundown_cue_remaining, '00:15')
	assert.equal(host.variableValues.rundown_show_variance, '-00:12')

	for (let channel = 5; channel <= 8; channel++) {
		const options = { channel: String(channel), state: 'on_air', input: INPUT_3_ID }
		const any = { ...options, input: 'any' }
		studio.pushActivator('Overlay' + channel, 3, '1')
		studio.pushActivator('Overlay' + channel + 'Any', null, '1')
		await waitUntil(() => host.evalFeedback('overlay_state', options))
		assert.equal(host.variableValues['overlay' + channel + '_title'], 'Lower Third')
		studio.pushActivator('Overlay' + channel + 'Any', null, '0')
		await waitUntil(() => !host.evalFeedback('overlay_state', any))
	}

	for (let slot = 1; slot <= 8; slot++) {
		const transition = host.presets['switcher_stinger_' + slot].steps[0].down[0]
		assert.equal(transition.options.effect, 'Stinger' + slot)
		assert.equal(transition.options.duration, 0)
		assert.ok(host.presets['overlay_' + slot + '_toggle'])
		assert.ok(host.variableDefinitions['overlay' + slot + '_state'])
	}

	// Apply live TCP activator diffs and verify feedbacks + variables update immediately
	studio.pushActivator('FadeToBlack', null, '1')
	studio.pushActivator('BusBVolume', null, '0.4200')
	studio.pushActivator('RundownHold', null, '1')
	studio.pushActivator('RundownOvertime', null, '1')
	studio.pushActivator('Input', 2, '1')
	studio.pushTally('211')

	await waitUntil(
		() =>
			host.evalFeedback('fade_to_black') === true &&
			host.variableValues.program_title === 'Intro Video' &&
			host.evalFeedback('input_tally', { mix: '0', input: INPUT_1_ID, state: 'preview' }) === true,
	)

	assert.equal(host.evalFeedback('fade_to_black'), true)
	assert.equal(host.variableValues.audio_bus_b_volume, '42')
	assert.equal(host.evalFeedback('rundown_state', { condition: 'held' }), true)
	assert.equal(host.evalFeedback('rundown_state', { condition: 'overtime' }), true)
	assert.equal(host.variableValues.rundown_status, 'HOLD')
	assert.equal(host.variableValues.program_title, 'Intro Video')
	assert.equal(host.variableValues.program_media_remaining, '00:55')
	assert.equal(host.variableValues.program_active_cue, 'Host Welcome')

	// Combined TCP Fullscreen activator triggers HTTP conditional refresh to distinguish Fullscreen 1 vs 2
	studio.snapshot.revision++
	studio.snapshot.outputs.fullscreen = { active: false, output_2_active: true }
	studio.pushActivator('Fullscreen', null, '1')

	await waitUntil(
		() =>
			host.evalFeedback('fullscreen_active', { output: '1' }) === false &&
			host.evalFeedback('fullscreen_active', { output: '2' }) === true,
	)
	assert.equal(host.evalFeedback('fullscreen_active', { output: '1' }), false)
	assert.equal(host.evalFeedback('fullscreen_active', { output: '2' }), true)

	// Verify Preset structure & definitions integrity (API 2.x two-argument setPresetDefinitions)
	assert.ok(host.presetStructure.length >= 7)
	for (const section of host.presetStructure) {
		assert.ok(section.id && section.name && Array.isArray(section.groups))
		for (const group of section.groups) {
			assert.equal(group.type, 'simple')
			for (const presetId of group.presets) {
				const preset = host.presets[presetId]
				assert.ok(preset, `Preset '${presetId}' missing from definitions`)
				assert.equal(preset.type, 'simple')
				for (const step of preset.steps) {
					for (const act of step.down) {
						assert.ok(host.actions[act.actionId], `Preset '${presetId}' references unknown action '${act.actionId}'`)
					}
				}
				for (const fb of preset.feedbacks) {
					assert.ok(
						host.feedbacks[fb.feedbackId],
						`Preset '${presetId}' references unknown feedback '${fb.feedbackId}'`,
					)
				}
			}
		}
	}
	await host.runAction('captions_push_text', { text: 'Hello', speaker: 'Ana' })
	assert.deepEqual(studio.dispatchedCommands.at(-1).body, {
		kind: 'function', function: 'PushCaptionText', params: { Value: 'Hello', SelectedName: 'Ana' },
	})
})

test('HTTP reconciliation preserves TCP Main tally and reports unskipped cue faults', async (t) => {
	const studio = new MockOpenMixStudio()
	await studio.start()
	t.after(() => studio.stop())

	const host = new TestCompanionHost()
	const controller = new OpenMixController(host, { idlePollIntervalMs: 5000 })
	t.after(() => controller.destroy())
	await controller.configure({
		host: '127.0.0.1',
		httpPort: studio.httpPort,
		tcpPort: studio.tcpPort,
		authMode: 'none',
	})

	const tally = (input, state) => host.evalFeedback('input_tally', { mix: '0', input, state })
	const fault = () => host.evalFeedback('rundown_state', { condition: 'fault' })
	assert.equal(fault(), false)

	// Both sides of the transition and a visible layer are on Program.
	studio.snapshot.overlays[0].state = 'Off'
	studio.pushTally('111')
	await waitUntil(() => tally(INPUT_2_ID, 'program') && tally(INPUT_3_ID, 'program'))

	studio.snapshot.revision++
	studio.snapshot.rundown.cue_faults = { [CUE_2_ID]: 'MissingInput' }
	studio.pushActivator('RundownFault', null, '1')
	await waitUntil(fault)
	await controller.refreshStateConditional()
	await waitUntil(() => controller.state.revision === studio.snapshot.revision)
	assert.equal(fault(), true)
	assert.equal(tally(INPUT_2_ID, 'program'), true)
	assert.equal(tally(INPUT_3_ID, 'program'), true)

	studio.snapshot.revision++
	studio.snapshot.rundown.cues[1].skipped = true
	studio.pushTally('112')
	await waitUntil(() => tally(INPUT_3_ID, 'preview'))
	await controller.refreshStateConditional()
	await waitUntil(() => controller.state.revision === studio.snapshot.revision)
	assert.equal(fault(), false)
	assert.equal(tally(INPUT_3_ID, 'preview'), true)
})

test('degrades cleanly on v1.0/v1.1 servers without rundown or media_cues capabilities', async (t) => {
	const studio = new MockOpenMixStudio({
		appVersion: '1.1.0',
		capabilities: createBaseCapabilities({ rundown: false, mediaCues: false }),
	})
	await studio.start()
	t.after(() => studio.stop())

	const host = new TestCompanionHost()
	const controller = new OpenMixController(host)
	t.after(() => controller.destroy())

	await controller.configure({
		host: '127.0.0.1',
		httpPort: studio.httpPort,
		tcpPort: studio.tcpPort,
		authMode: 'none',
	})

	assert.equal(host.currentStatus, STATUS.Ok)

	// Baseline v1 actions/feedbacks are registered
	assert.ok(host.actions.switcher_cut)
	assert.ok(host.actions.output_iso_recorder)
	assert.ok(host.feedbacks.input_tally)

	// Optional v1.2.0 surfaces are NOT registered when unadvertised
	assert.equal(host.actions.rundown_go, undefined)
	assert.equal(host.actions.media_jump_to_cue, undefined)
	assert.equal(host.feedbacks.rundown_state, undefined)
	assert.equal(host.feedbacks.rundown_cue_state, undefined)
	assert.equal(
		Object.keys(host.variableDefinitions).some((id) => id.startsWith('rundown_')),
		false,
	)
	assert.equal(
		host.presetStructure.some((s) => s.id === 'rundown'),
		false,
	)
})
