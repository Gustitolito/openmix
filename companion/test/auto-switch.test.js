import assert from 'node:assert/strict'
import test from 'node:test'

import { STATUS } from '../src/constants.js'
import { OpenMixController } from '../src/controller.js'
import { MockOpenMixStudio, TestCompanionHost, createBaseCapabilities } from './mock-studio.js'

async function connect(t, { capable = true, status = 'Active', enabled = true, switches = 7 } = {}) {
	const capabilities = capable
		? [...createBaseCapabilities(), 'voice_auto_switch']
		: createBaseCapabilities()
	const studio = new MockOpenMixStudio({ capabilities })
	studio.snapshot.auto_switch = {
		config: { enabled },
		status,
		last_switch_reason: null,
		switches_performed: switches,
	}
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

test('voice auto-switch actions dispatch the named functions', async (t) => {
	const { studio, host } = await connect(t)
	const run = async (actionId, options) => {
		const before = studio.dispatchedCommands.length
		await host.runAction(actionId, options)
		assert.equal(studio.dispatchedCommands.length, before + 1)
		return studio.dispatchedCommands[before].body
	}
	assert.deepEqual(await run('auto_switch_toggle', {}), {
		kind: 'function',
		function: 'ToggleAutoSwitch',
		params: {},
	})
	assert.deepEqual(await run('auto_switch_set_enabled', { enabled: 'false' }), {
		kind: 'function',
		function: 'SetAutoSwitchEnabled',
		params: { Value: 'false' },
	})
	assert.deepEqual(await run('auto_switch_set_enabled', { enabled: 'bogus' }), {
		kind: 'function',
		function: 'SetAutoSwitchEnabled',
		params: { Value: 'true' },
	})
	assert.deepEqual(await run('auto_switch_resume', {}), {
		kind: 'function',
		function: 'ResumeAutoSwitch',
		params: {},
	})
})

test('voice auto-switch feedbacks, variables and presets follow the snapshot', async (t) => {
	const armed = await connect(t)
	assert.equal(armed.host.evalFeedback('auto_switch_enabled', {}), true)
	assert.equal(armed.host.evalFeedback('auto_switch_override_active', {}), false)
	assert.equal(armed.host.variableValues.auto_switch_status, 'ACTIVE')
	assert.equal(armed.host.variableValues.auto_switch_switches, '7')
	for (const id of ['auto_switch_toggle', 'auto_switch_resume', 'auto_switch_on', 'auto_switch_off']) {
		assert.ok(armed.host.presets[id], id)
	}
	assert.equal(armed.host.presets.auto_switch_toggle.steps[0].down[0].actionId, 'auto_switch_toggle')

	const held = await connect(t, { status: 'ManualOverrideHold' });
	assert.equal(held.host.evalFeedback('auto_switch_override_active', {}), true)
	assert.equal(held.host.variableValues.auto_switch_status, 'OVERRIDE')

	const off = await connect(t, { status: 'Disabled', enabled: false, switches: 0 })
	assert.equal(off.host.evalFeedback('auto_switch_enabled', {}), false)
	assert.equal(off.host.variableValues.auto_switch_status, 'OFF')
})

test('servers without the voice_auto_switch capability expose no auto-switch controls', async (t) => {
	const { host } = await connect(t, { capable: false })
	for (const id of ['auto_switch_toggle', 'auto_switch_set_enabled', 'auto_switch_resume']) {
		assert.equal(host.actions[id], undefined)
	}
	assert.equal(host.feedbacks?.auto_switch_enabled, undefined)
	assert.equal(host.variableValues.auto_switch_status, undefined)
	assert.equal(host.presets.auto_switch_toggle, undefined)
})
