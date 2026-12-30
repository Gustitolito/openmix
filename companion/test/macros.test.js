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
	}
	studio.runningMacroIds = [...runningIds]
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
	return { studio, host, controller }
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

test('macro feedback, variable, and presets reflect live /api/v1/macros runtime independent of /state ETag', async (t) => {
	const { studio, host, controller } = await connect(t, { runningIds: [] })
	assert.equal(host.evalFeedback('macro_running', { macro: MACRO_ID }), false)
	assert.equal(host.evalFeedback('macro_running', { macro: '' }), false)
	assert.equal(host.variableValues.macros_running_count, '0')
	assert.ok(host.presets.macro_stop_all)
	assert.ok(host.presets[`macro_run_${MACRO_ID}`])

	// Change runtime status without bumping snapshot.revision (ETag returns 304)
	studio.runningMacroIds = [MACRO_ID]
	await controller.refreshStateConditional({ includeDiagnostics: false })
	assert.equal(host.evalFeedback('macro_running', { macro: MACRO_ID }), true)
	assert.equal(host.evalFeedback('macro_running', { macro: '' }), true)
	assert.equal(host.variableValues.macros_running_count, '1')

	// Removing automation from snapshot clears obsolete macros and runningIds
	studio.snapshot.revision++
	delete studio.snapshot.automation
	await controller.refreshStateConditional({ includeDiagnostics: false })
	assert.equal(controller.state.macros.list.length, 0)
	assert.equal(controller.state.macros.runningIds.size, 0)
	assert.equal(host.variableValues.macros_running_count, '0')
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
