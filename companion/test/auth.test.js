import assert from 'node:assert/strict'
import test from 'node:test'

import { getConfigFields, normalizeConfig, redactSecrets } from '../src/config.js'
import { STATUS } from '../src/constants.js'
import { OpenMixController } from '../src/controller.js'
import { MockOpenMixStudio, TestCompanionHost } from './mock-studio.js'

test('config fields mark tokens and passwords as secret-text and normalizeConfig validates bounds', () => {
	const fields = getConfigFields()
	const byId = Object.fromEntries(fields.map((f) => [f.id, f]))
	assert.equal(byId.bearerToken.type, 'secret-text')
	assert.equal(byId.basicPassword.type, 'secret-text')
	assert.equal(byId.host.default, '127.0.0.1')

	assert.equal(normalizeConfig({ host: 'bad host/path' }).ok, false)
	assert.equal(normalizeConfig({ host: '127.0.0.1', httpPort: 70000 }).ok, false)
	assert.equal(normalizeConfig({ host: '127.0.0.1', authMode: 'bearer' }, {}).ok, false)
	assert.equal(
		normalizeConfig({ host: '127.0.0.1', authMode: 'basic', basicUsername: 'a:b' }, { basicPassword: 'pw' }).ok,
		false,
	)
	assert.equal(
		normalizeConfig({ host: '127.0.0.1', authMode: 'bearer' }, { bearerToken: 'line1\r\nline2' }).ok,
		false,
	)

	const ok = normalizeConfig(
		{ host: '127.0.0.1', httpPort: 8088, tcpPort: 8099, authMode: 'bearer' },
		{ bearerToken: 'super-secret-token' },
	)
	assert.equal(ok.ok, true)
	assert.equal(ok.config.auth.token, 'super-secret-token')

	const redacted = redactSecrets(
		'Authorization: Bearer super-secret-token AUTH super-secret-token raw=super-secret-token',
		ok.config.auth,
	)
	assert.equal(redacted.includes('super-secret-token'), false)
})

test('Bearer and Basic authentication succeed across HTTP and TCP without leaking secrets', async (t) => {
	for (const authCase of [
		{
			label: 'Bearer',
			serverAuth: { mode: 'bearer', token: 'bearer-secret-999' },
			cfg: { authMode: 'bearer' },
			secrets: { bearerToken: 'bearer-secret-999' },
			secretStrings: ['bearer-secret-999'],
		},
		{
			label: 'Basic',
			serverAuth: { mode: 'basic', username: 'operator', password: 'basic-password-777' },
			cfg: { authMode: 'basic', basicUsername: 'operator' },
			secrets: { basicPassword: 'basic-password-777' },
			secretStrings: ['basic-password-777', Buffer.from('operator:basic-password-777').toString('base64')],
		},
	]) {
		await t.test(authCase.label, async (st) => {
			const studio = new MockOpenMixStudio({ auth: authCase.serverAuth })
			studio.snapshot.inputs[0].title = `Camera ${authCase.secretStrings[0]}`
			studio.snapshot.rundown.cues[0].title = `Opening ${authCase.secretStrings.at(-1)}`
			await studio.start()
			st.after(() => studio.stop())

			const host = new TestCompanionHost()
			const controller = new OpenMixController(host, {
				reconnectMinMs: 25,
				reconnectMaxMs: 50,
				idlePollIntervalMs: 5000,
			})
			st.after(() => controller.destroy())

			await controller.configure(
				{
					host: '127.0.0.1',
					httpPort: studio.httpPort,
					tcpPort: studio.tcpPort,
					...authCase.cfg,
				},
				authCase.secrets,
			)

			assert.equal(host.currentStatus, STATUS.Ok)
			assert.equal(controller.connected, true)
			assert.equal(host.variableValues.program_title, 'Camera [REDACTED]')
			assert.equal(host.presets.switcher_pgm_1.style.text, 'PGM 1\nCamera [REDACTED]')
			assert.equal(host.presets.rundown_cue_1.style.text, 'C1\nOpening [REDACTED]')
			assert.deepEqual(host.actions.switcher_preview_input.options[0].choices[0], {
				id: studio.snapshot.inputs[0].id,
				label: '1: Camera [REDACTED]',
			})
			assert.deepEqual(host.actions.rundown_select_next.options[0].choices[0], {
				id: studio.snapshot.rundown.cues[0].id,
				label: '1: Opening [REDACTED]',
			})

			// Verify credentials never appear in logs, statuses, or dynamic variables
			const allStrings = [
				...host.logs.map((l) => l.message),
				...host.statuses.map((s) => s.message ?? ''),
				...Object.values(host.variableValues).map(String),
			].join('\n')
			for (const secret of authCase.secretStrings) {
				assert.equal(allStrings.includes(secret), false, `Secret leaked in output for ${authCase.label}`)
			}
		})
	}
})

test('bad credentials enter AuthenticationFailure immediately and halt retries to prevent TCP lockout', async (t) => {
	const studio = new MockOpenMixStudio({
		auth: { mode: 'bearer', token: 'correct-token' },
	})
	await studio.start()
	t.after(() => studio.stop())

	const host = new TestCompanionHost()
	const controller = new OpenMixController(host, {
		reconnectMinMs: 20,
		reconnectMaxMs: 40,
	})
	t.after(() => controller.destroy())

	await controller.configure(
		{
			host: '127.0.0.1',
			httpPort: studio.httpPort,
			tcpPort: studio.tcpPort,
			authMode: 'bearer',
		},
		{ bearerToken: 'wrong-token' },
	)

	assert.equal(host.currentStatus, STATUS.AuthenticationFailure)
	assert.equal(controller.authHalted, true)
	assert.equal(controller.reconnectTimer, null)

	const failuresRightAfter = studio.httpAuthFailures
	const tcpAttemptsRightAfter = studio.tcpAuthAttempts

	// Wait longer than multiple backoff windows to confirm ZERO retry storm
	await new Promise((resolve) => setTimeout(resolve, 120))
	assert.equal(studio.httpAuthFailures, failuresRightAfter)
	assert.equal(studio.tcpAuthAttempts, tcpAttemptsRightAfter)
	assert.ok(studio.tcpAuthAttempts < 3, 'Must never approach OpenMix 3-attempt TCP lockout')

	// Updating config with valid credentials resumes and connects cleanly
	await controller.configure(
		{
			host: '127.0.0.1',
			httpPort: studio.httpPort,
			tcpPort: studio.tcpPort,
			authMode: 'bearer',
		},
		{ bearerToken: 'correct-token' },
	)
	assert.equal(host.currentStatus, STATUS.Ok)
	assert.equal(controller.authHalted, false)
})

test('TCP AUTH ER halts retries after a single attempt without triggering 3-attempt lockout', async (t) => {
	const studio = new MockOpenMixStudio({
		auth: { mode: 'bearer', token: 'tcp-secret' },
	})
	// Simulate HTTP accepting requests while TCP rejects wrong credential
	studio.verifyHttpAuth = () => true
	await studio.start()
	t.after(() => studio.stop())

	const host = new TestCompanionHost()
	const controller = new OpenMixController(host, {
		reconnectMinMs: 20,
		reconnectMaxMs: 40,
	})
	t.after(() => controller.destroy())

	await controller.configure(
		{
			host: '127.0.0.1',
			httpPort: studio.httpPort,
			tcpPort: studio.tcpPort,
			authMode: 'bearer',
		},
		{ bearerToken: 'bad-tcp-secret' },
	)

	assert.equal(host.currentStatus, STATUS.AuthenticationFailure)
	assert.equal(studio.tcpAuthAttempts, 1)

	await new Promise((resolve) => setTimeout(resolve, 100))
	assert.equal(studio.tcpAuthAttempts, 1, 'TCP auth must not retry after AUTH ER')
})

test('invalid configuration sets BadConfig without opening connections', async () => {
	const host = new TestCompanionHost()
	const controller = new OpenMixController(host)
	await controller.configure({ host: '', httpPort: 8088, tcpPort: 8099, authMode: 'none' }, {})
	assert.equal(host.currentStatus, STATUS.BadConfig)
	assert.equal(controller.connected, false)
	controller.destroy()
})
