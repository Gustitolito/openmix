import assert from 'node:assert/strict'
import test from 'node:test'

import { OpenMixHttpClient, OpenMixHttpError } from '../src/http-client.js'
import { computeMediaTiming, formatDurationMs, formatSignedMs, parseAudioBusRouting, parseStreamStatus } from '../src/state.js'
import { OpenMixTcpClient, isTcpAuthError, parseTcpLine } from '../src/tcp-client.js'
import { MockOpenMixStudio } from './mock-studio.js'

test('parseTcpLine parses all documented OpenMix :8099 response frames accurately', () => {
	assert.deepEqual(parseTcpLine('VERSION OK OpenMix 0.1.0\r\n'), {
		type: 'version_ok',
		banner: 'OpenMix 0.1.0',
	})
	assert.deepEqual(parseTcpLine('AUTH OK\r\n'), { type: 'auth_ok' })
	assert.deepEqual(parseTcpLine('SUBSCRIBE OK TALLY\r\n'), { type: 'subscribe_ok', topic: 'TALLY' })
	assert.deepEqual(parseTcpLine('SUBSCRIBE OK ACTS\r\n'), { type: 'subscribe_ok', topic: 'ACTS' })
	assert.deepEqual(parseTcpLine('TALLY OK 120\r\n'), { type: 'tally', digits: '120' })
	assert.deepEqual(parseTcpLine('TALLY OK \r\n'), { type: 'tally', digits: '' })
	assert.deepEqual(parseTcpLine('ACTS OK Input 2 1\r\n'), {
		type: 'activator',
		name: 'Input',
		slot: 2,
		value: '1',
	})
	assert.deepEqual(parseTcpLine('ACTS OK InputVolume 1 0.7500\r\n'), {
		type: 'activator',
		name: 'InputVolume',
		slot: 1,
		value: '0.7500',
	})
	assert.deepEqual(parseTcpLine('ACTS OK Recording 1\r\n'), {
		type: 'activator',
		name: 'Recording',
		slot: null,
		value: '1',
	})
	assert.deepEqual(parseTcpLine('ACTS OK RundownOvertime 1\r\n'), {
		type: 'activator',
		name: 'RundownOvertime',
		slot: null,
		value: '1',
	})
	const authErr = parseTcpLine('AUTH ER Invalid credentials\r\n')
	assert.deepEqual(authErr, { type: 'error', verb: 'AUTH', reason: 'Invalid credentials' })
	assert.equal(isTcpAuthError(authErr), true)

	const unauthErr = parseTcpLine('ER Authentication required\r\n')
	assert.deepEqual(unauthErr, { type: 'error', verb: null, reason: 'Authentication required' })
	assert.equal(isTcpAuthError(unauthErr), true)
})

test('wire parsing helpers handle Rust serde formats for AudioBusRouting, StreamStatus, and trim timing', () => {
	const fromFlags = parseAudioBusRouting('MASTER | BUS_A | BUS_G')
	assert.equal(fromFlags.M, true)
	assert.equal(fromFlags.A, true)
	assert.equal(fromFlags.B, false)
	assert.equal(fromFlags.G, true)

	const fromMask = parseAudioBusRouting(0b0000_0101) // M + B
	assert.equal(fromMask.M, true)
	assert.equal(fromMask.A, false)
	assert.equal(fromMask.B, true)

	assert.equal(parseStreamStatus('Live').isLive, true)
	assert.equal(parseStreamStatus('Connecting').isActive, true)
	assert.equal(parseStreamStatus({ Reconnecting: { attempt: 3 } }).isActive, true)
	assert.equal(parseStreamStatus({ Error: 'TLS error' }).isError, true)
	assert.equal(parseStreamStatus('Stopped').isActive, false)

	assert.equal(formatDurationMs(65_000), '01:05')
	assert.equal(formatDurationMs(3_661_000), '01:01:01')
	assert.equal(formatSignedMs(75_000), '+01:15')
	assert.equal(formatSignedMs(-12_000), '-00:12')
	assert.equal(formatSignedMs(0), '00:00')

	const timing = computeMediaTiming({
		source: { kind: 'video_file' },
		playback: {
			position_ms: 15_000,
			duration_ms: 90_000,
			mark_in_ms: 5_000,
			mark_out_ms: 80_000,
			skip_segments: [{ start_ms: 30_000, end_ms: 40_000 }],
			cues: [
				{ id: 'c1', label: 'Intro', position_ms: 10_000 },
				{ id: 'c2', label: 'Mid', position_ms: 50_000 },
			],
		},
	})
	// Remaining = (80_000 - 15_000) - 10_000 skipped = 55_000 ms
	assert.equal(timing.remainingMs, 55_000)
	assert.equal(timing.activeCueLabel, 'Intro')
})

test('HTTP client verifies API v1 header/major, supports ETag 304 caching, and never requests WebSocket routes', async (t) => {
	const studio = new MockOpenMixStudio()
	await studio.start()
	t.after(() => studio.stop())

	const client = new OpenMixHttpClient({
		host: '127.0.0.1',
		httpPort: studio.httpPort,
		auth: { mode: 'none' },
		requestTimeoutMs: 2000,
	})
	t.after(() => client.close())

	const ver = await client.getVersion()
	assert.equal(ver.api_major, 1)
	assert.ok(ver.capabilities.includes('switcher'))

	const first = await client.getState({ conditional: true })
	assert.equal(first.notModified, false)
	assert.equal(first.etag, '"1"')
	assert.equal(first.snapshot.revision, 1)

	const second = await client.getState({ conditional: true })
	assert.equal(second.notModified, true)
	assert.equal(second.snapshot, null)

	// Mutate revision -> conditional GET returns fresh snapshot
	studio.snapshot.revision = 2
	const third = await client.getState({ conditional: true })
	assert.equal(third.notModified, false)
	assert.equal(third.etag, '"2"')
	assert.equal(third.snapshot.revision, 2)

	assert.equal(
		studio.httpRequests.some((r) => r.path.includes('/ws')),
		false,
		'Must never request /api/v1/ws or /api/v1/ws-ticket',
	)
})

test('HTTP client rejects mismatched X-OpenMix-Api-Version header or api_major != 1', async (t) => {
	const badHeaderStudio = new MockOpenMixStudio({ apiVersionHeader: '2' })
	await badHeaderStudio.start()
	t.after(() => badHeaderStudio.stop())

	const client = new OpenMixHttpClient({
		host: '127.0.0.1',
		httpPort: badHeaderStudio.httpPort,
		auth: { mode: 'none' },
		requestTimeoutMs: 2000,
	})
	t.after(() => client.close())

	await assert.rejects(
		() => client.getVersion(),
		(err) => err instanceof OpenMixHttpError && err.code === 'IncompatibleApiVersion',
	)
})

test('TCP client completes banner, SUBSCRIBE TALLY (initial digits), and diff-only SUBSCRIBE ACTS handshake', async (t) => {
	const studio = new MockOpenMixStudio()
	await studio.start()
	t.after(() => studio.stop())

	const tcp = new OpenMixTcpClient({
		host: '127.0.0.1',
		tcpPort: studio.tcpPort,
		auth: { mode: 'none' },
		requestTimeoutMs: 2000,
	})
	t.after(() => tcp.close({ sendQuit: true }))

	const receivedTallies = []
	const receivedActs = []
	let banner = null

	const readyPromise = new Promise((resolve, reject) => {
		tcp.on('banner', (b) => {
			banner = b
		})
		tcp.on('tally', (d) => receivedTallies.push(d))
		tcp.on('activator', (a) => receivedActs.push(a))
		tcp.on('ready', resolve)
		tcp.on('transport_error', reject)
		tcp.on('auth_error', reject)
	})

	tcp.connect()
	await readyPromise

	assert.equal(banner, 'OpenMix 0.1.0')
	assert.deepEqual(receivedTallies, ['121'])
	assert.equal(receivedActs.length, 0, 'SUBSCRIBE ACTS must emit diffs only (no initial dump)')

	// Push an activator diff and verify receipt
	const actPromise = new Promise((resolve) => tcp.once('activator', resolve))
	studio.pushActivator('FadeToBlack', null, '1')
	const act = await actPromise
	assert.deepEqual(act, { name: 'FadeToBlack', slot: null, value: '1' })

	// Explicit ACTS query works while ready
	const queryPromise = new Promise((resolve) => tcp.once('activator', resolve))
	tcp.queryActivator('Recording')
	const queried = await queryPromise
	assert.deepEqual(queried, { name: 'Recording', slot: null, value: '1' })
})
