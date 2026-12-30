import assert from 'node:assert/strict'
import test from 'node:test'

import { STATUS } from '../src/constants.js'
import { OpenMixController } from '../src/controller.js'
import { MockOpenMixStudio, TestCompanionHost, createBaseCapabilities } from './mock-studio.js'

async function connect(t, capabilities = ['audio_auto_ducking', 'broadcast_audio_dsp']) {
	const studio = new MockOpenMixStudio({ capabilities: [...createBaseCapabilities(), ...capabilities] })
	studio.snapshot.audio.ducking = { enabled: true }
	studio.snapshot.audio.loudness_target = { target_lufs: -23 }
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
	return { studio, host }
}


test('broadcast actions, feedback, variables and presets use the v1 contract', async (t) => {
	const { studio, host } = await connect(t)
	assert.equal(host.evalFeedback('audio_ducking_enabled', {}), true)
	assert.equal(host.variableValues.audio_ducking_enabled, 'true')
	assert.equal(host.variableValues.audio_loudness_target_lufs, '-23')
	for (const id of ['audio_ducking_toggle', 'audio_ducking_on', 'audio_ducking_off', 'audio_reset_loudness', 'audio_dsp_MasterEbuR128']) {
		assert.ok(host.presets[id], id)
	}
	for (const [id, options, fn, params] of [
		['audio_ducking_toggle', {}, 'ToggleDucking', {}],
		['audio_ducking_set_enabled', { enabled: 'false' }, 'SetDuckingEnabled', { Value: 'false' }],
		['audio_dsp_apply_preset', { target: 'bus:M', preset: 'MasterEbuR128' }, 'ApplyAudioDspPreset', { Bus: 'M', Value: 'MasterEbuR128' }],
		['audio_dsp_apply_preset', { target: '1', preset: 'BroadcastVoice' }, 'ApplyAudioDspPreset', { Input: '1', Value: 'BroadcastVoice' }],
		['audio_reset_loudness', {}, 'ResetLoudness', {}],
	]) {
		await host.runAction(id, options)
		assert.deepEqual(studio.dispatchedCommands.at(-1).body, { kind: 'function', function: fn, params })
	}
})

test('older studios hide broadcast controls', async (t) => {
	const { host } = await connect(t, [])
	assert.equal(host.actions.audio_ducking_toggle, undefined)
	assert.equal(host.actions.audio_reset_loudness, undefined)
	assert.equal(host.presets.audio_ducking_toggle, undefined)
	assert.equal(host.variableValues.audio_loudness_target_lufs, undefined)
})
