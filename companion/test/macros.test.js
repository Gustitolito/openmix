import assert from 'node:assert/strict'
import test from 'node:test'

import { STATUS } from '../src/constants.js'
import { OpenMixController } from '../src/controller.js'
import { MockOpenMixStudio, TestCompanionHost, createBaseCapabilities } from './mock-studio.js'

const MACRO_ID = '11111111-1111-4111-8111-111111111111'

async function connect(t, { capable = true, runningIds = [] } = {}) {
	const capabilities = capable
		? [...createBaseCapabilities(), 'macros', 'native_osc', 'native_midi']
		: createBaseCapabilities()
	const studio = new MockOpenMixStudio({ capabilities })
	studio.snapshot.automation = {
		macros: [{ id: MACRO_ID, name: 'Go Live', category: 'Red', steps: [] }],
		running_macro_ids: runningIds,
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

test('macro actions dispatch RunMacro, StopMacro, and StopAllMacros', async (t) => {
	const { studio, host } = await connect(t)
	const run = async (actionId, options) => {
		const before = studio.dispatchedCommands.length
		await host.runAction(actionId, options)
		assert.equal(studio.dispatchedCommands.length, before + 1)
		return studio.dispatchedCommands[before].body
	}
	assert.deepEqual(await run('macro_run', { macro: MACRO_ID }), {
		kind: 'function',
		function: 'RunMacro',
		params: { Value: MACRO_ID },
	})
	assert.deepEqual(await run('macro_stop', { macro: MACRO_ID }), {
		kind: 'function',
		function: 'StopMacro',
		params: { Value: MACRO_ID },
	})
	assert.deepEqual(await run('macro_stop_all', {}), {
		kind: 'function',
		function: 'StopAllMacros',
		params: {},
	})
})

test('macro feedback, variable, and presets reflect running state', async (t) => {
	const idle = await connect(t, { runningIds: [] })
	assert.equal(idle.host.evalFeedback('macro_running', { macro: MACRO_ID }), false)
	assert.equal(idle.host.evalFeedback('macro_running', { macro: '' }), false)
	assert.equal(idle.host.variableValues.macros_running_count, '0')
	assert.ok(idle.host.presets.macro_stop_all)
	assert.ok(idle.host.presets[`macro_run_${MACRO_ID}`])

	const running = await connect(t, { runningIds: [MACRO_ID] })
	assert.equal(running.host.evalFeedback('macro_running', { macro: MACRO_ID }), true)
	assert.equal(running.host.evalFeedback('macro_running', { macro: '' }), true)
	assert.equal(running.host.variableValues.macros_running_count, '1')
})

test('servers without the macros capability expose no macro controls', async (t) => {
	const { host } = await connect(t, { capable: false })
	for (const id of ['macro_run', 'macro_stop', 'macro_stop_all']) {
		assert.equal(host.actions[id], undefined)
	}
	assert.equal(host.feedbacks?.macro_running, undefined)
	assert.equal(host.variableValues.macros_running_count, undefined)
	assert.equal(host.presets.macro_stop_all, undefined)
})
