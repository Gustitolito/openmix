import assert from 'node:assert/strict'
import test from 'node:test'

import { STATUS } from '../src/constants.js'
import { OpenMixController, computeBackoffDelayMs } from '../src/controller.js'
import { INPUT_1_ID, MockOpenMixStudio, TestCompanionHost } from './mock-studio.js'

test('computeBackoffDelayMs grows exponentially, clamps at maxMs, and applies bounded jitter', () => {
	const d0 = computeBackoffDelayMs(0, { minMs: 1000, maxMs: 30000, random: () => 0.5 })
	const d1 = computeBackoffDelayMs(1, { minMs: 1000, maxMs: 30000, random: () => 0.5 })
	const d2 = computeBackoffDelayMs(2, { minMs: 1000, maxMs: 30000, random: () => 0.5 })
	const dCapMin = computeBackoffDelayMs(10, { minMs: 1000, maxMs: 30000, random: () => 0 })
	const dCapMax = computeBackoffDelayMs(10, { minMs: 1000, maxMs: 30000, random: () => 1 })

	assert.equal(d0, 1000)
	assert.equal(d1, 2000)
	assert.equal(d2, 4000)
	assert.equal(dCapMin, 22500)
	assert.equal(dCapMax, 37500)
})

test('disconnect transitions to ConnectionFailure, drops stale presses, and fully resyncs state on reconnect', async (t) => {
	const studio = new MockOpenMixStudio({
		auth: { mode: 'bearer', token: 'reconnect-secret' },
	})
	await studio.start()
	t.after(() => studio.stop())

	const host = new TestCompanionHost()
	const controller = new OpenMixController(host, {
		reconnectMinMs: 40,
		reconnectMaxMs: 80,
		idlePollIntervalMs: 5000,
		random: () => 0.5,
	})
	t.after(() => controller.destroy())

	await controller.configure(
		{
			host: '127.0.0.1',
			httpPort: studio.httpPort,
			tcpPort: studio.tcpPort,
			authMode: 'bearer',
		},
		{ bearerToken: 'reconnect-secret' },
	)
	assert.equal(host.currentStatus, STATUS.Ok)

	const versionCallsBefore = studio.httpRequests.filter((r) => r.path === '/api/v1/version').length

	// Simulate studio state mutating while connection drops
	studio.snapshot.revision++
	studio.snapshot.inputs.push({
		id: '99999999-9999-4999-8999-999999999999',
		slot: 4,
		title: 'Guest Camera',
		short_title: 'GUEST',
		category: 'Cyan',
		source: { kind: 'blank' },
		playback: {
			state: 'Running',
			position_ms: 0,
			duration_ms: 0,
			loop_enabled: false,
			mark_in_ms: null,
			mark_out_ms: null,
			skip_segments: [],
			cues: [],
			active_playlist_index: null,
		},
		audio: {
			has_audio: true,
			volume: 100,
			muted: false,
			solo: false,
			auto_mix: true,
			buses: 'MASTER',
			effective_on_air: false,
		},
		ptz: null,
	})
	studio.snapshot.mixes[0].program = '99999999-9999-4999-8999-999999999999'

	// Drop TCP connection abruptly
	const failPromise = host.waitForStatus(STATUS.ConnectionFailure, 2000)
	studio.dropTcpClients()
	await failPromise
	assert.equal(controller.connected, false)

	// Press buttons while disconnected -> must be ignored and NEVER queued/replayed on reconnect
	const dispatchedBeforeDrop = studio.dispatchedCommands.length
	await host.runAction('switcher_cut', { mix: '0', input: INPUT_1_ID })
	await host.runAction('rundown_go', {})
	assert.equal(studio.dispatchedCommands.length, dispatchedBeforeDrop)

	// Wait for automatic reconnect and full state resync
	await host.waitForStatus(STATUS.Ok, 3000)
	assert.equal(controller.connected, true)

	// Verify /api/v1/version re-ran, state re-seeded with new Input 4, and ZERO stale actions replayed
	const versionCallsAfter = studio.httpRequests.filter((r) => r.path === '/api/v1/version').length
	assert.ok(versionCallsAfter > versionCallsBefore, 'Reconnect must re-verify /api/v1/version')
	assert.equal(studio.dispatchedCommands.length, dispatchedBeforeDrop, 'Stale disconnected actions must not replay')
	assert.equal(host.variableValues.program_title, 'Guest Camera')
	assert.equal(host.variableValues.program_slot, '4')
	assert.ok(
		host.actions.switcher_cut_direct.options[0].choices.some((c) => c.id === '99999999-9999-4999-8999-999999999999'),
		'Dynamic input dropdowns must refresh after reconnect',
	)
})
