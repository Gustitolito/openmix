import assert from 'node:assert/strict'
import test from 'node:test'

import { STATUS } from '../src/constants.js'
import { OpenMixController } from '../src/controller.js'
import {
	CUE_2_ID,
	DATA_SOURCE_1_ID,
	INPUT_1_ID,
	INPUT_2_ID,
	INPUT_3_ID,
	MEDIA_CUE_1_ID,
	MockOpenMixStudio,
	TestCompanionHost,
} from './mock-studio.js'

test('dispatches mapped v1 baseline and optional v1.2.0 actions to expected API v1 routes and payloads', async (t) => {
	const studio = new MockOpenMixStudio()
	await studio.start()
	t.after(() => studio.stop())

	const host = new TestCompanionHost()
	const controller = new OpenMixController(host, { refreshDebounceMs: 5000, idlePollIntervalMs: 5000 })
	t.after(() => controller.destroy())

	await controller.configure({
		host: '127.0.0.1',
		httpPort: studio.httpPort,
		tcpPort: studio.tcpPort,
		authMode: 'none',
	})
	assert.equal(host.currentStatus, STATUS.Ok)

	const runAndPop = async (actionId, options) => {
		const before = studio.dispatchedCommands.length
		await host.runAction(actionId, options)
		assert.equal(studio.dispatchedCommands.length, before + 1, `Action ${actionId} should dispatch 1 command`)
		return studio.dispatchedCommands[before]
	}

	// Switcher
	assert.deepEqual((await runAndPop('switcher_cut', { mix: '1', input: INPUT_2_ID })).body, {
		kind: 'function',
		function: 'Cut',
		params: { Mix: '1', Input: INPUT_2_ID },
	})
	assert.deepEqual((await runAndPop('switcher_transition', { effect: 'Wipe', duration: 750, mix: '0', input: '' })).body, {
		kind: 'function',
		function: 'Wipe',
		params: { Mix: '0', Duration: '750' },
	})
	assert.deepEqual((await runAndPop('switcher_transition_slot', { slot: '3', mix: '0', input: '' })).body, {
		kind: 'function',
		function: 'Transition3',
		params: { Mix: '0' },
	})
	assert.deepEqual((await runAndPop('switcher_fade_to_black', { duration: 400 })).body, {
		kind: 'function',
		function: 'FadeToBlack',
		params: { Duration: '400' },
	})
	assert.deepEqual((await runAndPop('switcher_set_fader', { mix: '0', value: 128 })).body, {
		kind: 'function',
		function: 'SetFader',
		params: { Mix: '0', Value: '128' },
	})

	for (let slot = 1; slot <= 8; slot++) {
		const effect = 'Stinger' + slot
		assert.deepEqual((await runAndPop('switcher_transition', { effect, duration: 0, mix: '0' })).body, {
			kind: 'function',
			function: effect,
			params: { Mix: '0' },
		})
	}

	// Overlays
	assert.deepEqual((await runAndPop('overlay_control', { channel: '8', mode: 'in', input: INPUT_3_ID })).body, {
		kind: 'function',
		function: 'OverlayInput8In',
		params: { Input: INPUT_3_ID },
	})
	assert.deepEqual((await runAndPop('overlay_control', { channel: '2', mode: 'in', input: INPUT_3_ID })).body, {
		kind: 'function',
		function: 'OverlayInput2In',
		params: { Input: INPUT_3_ID },
	})
	assert.deepEqual((await runAndPop('overlay_control', { channel: '1', mode: 'preview', input: INPUT_2_ID })).body, {
		kind: 'function',
		function: 'PreviewOverlayInput1',
		params: { Input: INPUT_2_ID },
	})
	assert.deepEqual((await runAndPop('overlay_all_off', { immediate: true })).body, {
		kind: 'function',
		function: 'OverlayInputAllOff',
		params: { Value: 'immediate' },
	})

	// Audio
	assert.deepEqual((await runAndPop('audio_input_volume', { input: INPUT_1_ID, mode: 'increase', amount: 10 })).body, {
		kind: 'function',
		function: 'SetVolume',
		params: { Input: INPUT_1_ID, Value: '+=10' },
	})
	assert.deepEqual((await runAndPop('audio_input_bus', { input: INPUT_1_ID, bus: 'B', mode: 'on' })).body, {
		kind: 'function',
		function: 'AudioBusOn',
		params: { Input: INPUT_1_ID, Value: 'B' },
	})
	assert.deepEqual((await runAndPop('audio_bus_solo', { bus: 'C', mode: 'on' })).body, {
		kind: 'function',
		function: 'BusXSoloOn',
		params: { Value: 'C' },
	})
	assert.deepEqual((await runAndPop('audio_bus_volume', { bus: 'Master', mode: 'decrease', amount: 5 })).body, {
		kind: 'function',
		function: 'SetMasterVolume',
		params: { Value: '-=5' },
	})

	// Outputs (Recording pause via CoreCommand, Streaming Channel, ISO Record, Fullscreen 2, Virtual Camera)
	assert.deepEqual((await runAndPop('output_recording_pause', { mode: 'resume' })).body, {
		kind: 'core',
		command: { SetRecordingPaused: { paused: false } },
	})
	assert.deepEqual((await runAndPop('output_streaming', { channel: '2', mode: 'start' })).body, {
		kind: 'function',
		function: 'StartStreaming',
		params: { Channel: '2' },
	})
	assert.deepEqual((await runAndPop('output_streaming', { channel: 'all', mode: 'stop' })).body, {
		kind: 'function',
		function: 'StopStreaming',
		params: {},
	})
	assert.deepEqual((await runAndPop('output_iso_recorder', { mode: 'start' })).body, {
		kind: 'function',
		function: 'StartIsoRecord',
		params: {},
	})
	assert.deepEqual((await runAndPop('output_fullscreen', { output: '2', mode: 'on' })).body, {
		kind: 'function',
		function: 'Fullscreen2On',
		params: {},
	})
	assert.deepEqual((await runAndPop('output_virtual_camera', { mode: 'toggle' })).body, {
		kind: 'function',
		function: 'ToggleVirtualCamera',
		params: {},
	})

	// Media, Replay, Titles, Data Sources, PTZ
	assert.deepEqual((await runAndPop('media_set_position', { input: INPUT_2_ID, mode: 'increase', positionMs: 5000 })).body, {
		kind: 'function',
		function: 'SetPosition',
		params: { Input: INPUT_2_ID, Value: '+=5000' },
	})
	assert.deepEqual((await runAndPop('replay_play_events', { action: 'ReplayPlayEventByIndexToOutput', index: 3 })).body, {
		kind: 'function',
		function: 'ReplayPlayEventByIndexToOutput',
		params: { Value: '3' },
	})
	const titleCmd = await runAndPop('title_animation', { input: INPUT_3_ID, action: 'outro' })
	assert.equal(titleCmd.route, `/api/v1/titles/${INPUT_3_ID}/animation`)
	assert.deepEqual(titleCmd.body, { action: 'outro' })

	assert.deepEqual(
		(await runAndPop('data_source_control', { source: DATA_SOURCE_1_ID, action: 'DataSourceSelectRow', row: 4 })).body,
		{
			kind: 'function',
			function: 'DataSourceSelectRow',
			params: { Value: `${DATA_SOURCE_1_ID},4` },
		},
	)
	assert.deepEqual((await runAndPop('ptz_preset', { input: INPUT_1_ID, action: 'PTZSavePreset', slot: 5, name: 'Wide' })).body, {
		kind: 'function',
		function: 'PTZSavePreset',
		params: { Input: INPUT_1_ID, Value: '5,Wide' },
	})

	// Optional v1.2.0 Media Cues & Rundown named functions
	for (const cue of [MEDIA_CUE_1_ID, 'Host Welcome']) {
		assert.deepEqual((await runAndPop('media_jump_to_cue', { input: INPUT_2_ID, cue })).body, {
			kind: 'function',
			function: 'JumpToCue',
			params: { Input: INPUT_2_ID, Value: MEDIA_CUE_1_ID },
		})
	}
	assert.deepEqual((await runAndPop('media_cue_step', { input: INPUT_2_ID, direction: 'NextCue' })).body, {
		kind: 'function',
		function: 'NextCue',
		params: { Input: INPUT_2_ID },
	})
	assert.deepEqual((await runAndPop('rundown_go', {})).body, {
		kind: 'function',
		function: 'RundownGo',
		params: {},
	})
	assert.deepEqual((await runAndPop('rundown_hold', { mode: 'RundownHoldOn' })).body, {
		kind: 'function',
		function: 'RundownHoldOn',
		params: {},
	})
	for (const cue of [CUE_2_ID, '2']) {
		assert.deepEqual((await runAndPop('rundown_select_next', { cue })).body, {
			kind: 'function',
			function: 'RundownSelectNext',
			params: { Value: CUE_2_ID },
		})
	}
	const compactCueId = CUE_2_ID.replaceAll('-', '')
	assert.deepEqual((await runAndPop('rundown_select_next', { cue: compactCueId })).body, {
		kind: 'function',
		function: 'RundownSelectNext',
		params: { Value: compactCueId },
	})
	assert.deepEqual((await runAndPop('rundown_skip', { cue: 2 })).body, {
		kind: 'function',
		function: 'RundownSkip',
		params: { Value: CUE_2_ID },
	})
	assert.deepEqual((await runAndPop('rundown_skip', { cue: '' })).body, {
		kind: 'function',
		function: 'RundownSkip',
		params: {},
	})

	const playlist = studio.snapshot.inputs[1]
	const activeEntryCue = '99999999-9999-4999-8999-999999999999'
	playlist.source = {
		kind: 'playlist',
		items: [
			{ cues: [{ id: MEDIA_CUE_1_ID, label: 'Host Welcome' }] },
			{ cues: [{ id: activeEntryCue, label: 'Host Welcome' }] },
		],
	}
	playlist.playback.active_playlist_index = 1
	studio.snapshot.revision++
	await controller.refreshStateConditional()
	assert.deepEqual((await runAndPop('media_jump_to_cue', { input: '2', cue: 'Host Welcome' })).body, {
		kind: 'function',
		function: 'JumpToCue',
		params: { Input: '2', Value: activeEntryCue },
	})
})

test('CoreConflict rejection surfaces warning without crashing or disconnecting', async (t) => {
	const studio = new MockOpenMixStudio()
	studio.protectedOutputsConflict = true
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

	await host.runAction('switcher_cut', { mix: '0', input: '' })

	assert.equal(host.currentStatus, STATUS.Ok, 'CoreConflict must not disconnect the instance')
	assert.equal(controller.connected, true)
	assert.ok(
		host.logs.some((entry) => entry.level === 'warn' && entry.message.includes('CoreConflict')),
		'Expected warning log mentioning CoreConflict',
	)
})
