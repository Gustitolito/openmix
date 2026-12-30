/**
 * In-process OpenMix Studio HTTP/JSON v1 + TCP Tally/Activators mock server
 * and Companion host test adapter for built-in Node.js tests.
 */

import http from 'node:http'
import net from 'node:net'

export const INPUT_1_ID = '11111111-1111-4111-8111-111111111111'
export const INPUT_2_ID = '22222222-2222-4222-8222-222222222222'
export const INPUT_3_ID = '33333333-3333-4333-8333-333333333333'
export const DATA_SOURCE_1_ID = '44444444-4444-4444-8444-444444444444'
export const CUE_1_ID = '55555555-5555-4555-8555-555555555555'
export const CUE_2_ID = '66666666-6666-4666-8666-666666666666'
export const MEDIA_CUE_1_ID = '77777777-7777-4777-8777-777777777777'

export function createBaseCapabilities({ rundown = true, mediaCues = true } = {}) {
	const caps = [
		'switcher',
		'overlays',
		'extended_overlays',
		'audio_mixer',
		'recording',
		'iso_recording',
		'streaming',
		'openmix_call',
		'fullscreen_outputs',
		'web_controller',
		'animated_titles',
		'live_data_sources',
		'instant_replay',
		'virtual_camera',
		'web_browser',
		'ptz',
		'media_plugins',
		'app_audio',
	]
	if (rundown) caps.push('rundown')
	if (mediaCues) caps.push('media_cues')
	return caps
}

export function createDefaultSnapshot({ includeRundown = true } = {}) {
	const snapshot = {
		revision: 1,
		clock_us: 1_000_000,
		preset_dirty: false,
		production: {
			width: 1920,
			height: 1080,
			frame_rate: { num: 60, den: 1 },
			sample_rate_hz: 48000,
			tally_includes_layers: true,
		},
		inputs: [
			{
				id: INPUT_1_ID,
				slot: 1,
				title: 'Camera 1',
				short_title: 'CAM 1',
				category: 'Blue',
				source: { kind: 'capture_device', device_id: 'cam1' },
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
					volume: 85,
					muted: false,
					solo: false,
					auto_mix: true,
					buses: 'MASTER | BUS_A',
					effective_on_air: true,
				},
				ptz: { enabled: true, default_speed: 0.5 },
			},
			{
				id: INPUT_2_ID,
				slot: 2,
				title: 'Intro Video',
				short_title: 'INTRO',
				category: 'Green',
				source: { kind: 'video_file', path: 'intro.mp4' },
				playback: {
					state: 'Running',
					position_ms: 15000,
					duration_ms: 90000,
					loop_enabled: false,
					mark_in_ms: 5000,
					mark_out_ms: 80000,
					skip_segments: [{ start_ms: 30000, end_ms: 40000, label: 'Dead Air' }],
					cues: [
						{ id: MEDIA_CUE_1_ID, label: 'Host Welcome', position_ms: 10000 },
						{ id: '88888888-8888-4888-8888-888888888888', label: 'Outro', position_ms: 60000 },
					],
					active_playlist_index: null,
				},
				audio: {
					has_audio: true,
					volume: 100,
					muted: true,
					solo: true,
					auto_mix: false,
					buses: 'MASTER',
					effective_on_air: false,
				},
				ptz: null,
			},
			{
				id: INPUT_3_ID,
				slot: 3,
				title: 'Lower Third',
				short_title: 'L3',
				category: 'Yellow',
				source: { kind: 'title', template_path: 'lower-third.json' },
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
					has_audio: false,
					volume: 100,
					muted: false,
					solo: false,
					auto_mix: true,
					buses: 'MASTER',
					effective_on_air: false,
				},
				ptz: null,
			},
		],
		data_sources: [
			{ id: DATA_SOURCE_1_ID, name: 'Scoreboard', row_count: 10 },
		],
		data_bindings: [],
		mixes: [
			{ id: 'Main', program: INPUT_1_ID, preview: INPUT_2_ID, fade_to_black: { active: false } },
			{ id: 'Mix2', program: INPUT_2_ID, preview: INPUT_1_ID, fade_to_black: { active: false } },
			{ id: 'Mix3', program: null, preview: null, fade_to_black: { active: false } },
			{ id: 'Mix4', program: null, preview: null, fade_to_black: { active: false } },
		],
		overlays: [
			{ channel: 'Channel1', state: 'OnAir', input: INPUT_3_ID },
			{ channel: 'Channel2', state: 'Previewing', input: INPUT_2_ID },
			{ channel: 'Channel3', state: 'Off', input: null },
			{ channel: 'Channel4', state: 'Off', input: null },
			{ channel: 'Channel5', state: 'Off', input: null },
			{ channel: 'Channel6', state: 'Off', input: null },
			{ channel: 'Channel7', state: 'Off', input: null },
			{ channel: 'Channel8', state: 'Off', input: null },
		],
		audio: {
			buses: [
				{ id: 'Master', name: 'Master', volume: 90, muted: false, solo: false },
				{ id: 'BusA', name: 'Bus A', volume: 75, muted: true, solo: true },
				{ id: 'BusB', name: 'Bus B', volume: 100, muted: false, solo: false },
				{ id: 'BusC', name: 'Bus C', volume: 100, muted: false, solo: false },
				{ id: 'BusD', name: 'Bus D', volume: 100, muted: false, solo: false },
				{ id: 'BusE', name: 'Bus E', volume: 100, muted: false, solo: false },
				{ id: 'BusF', name: 'Bus F', volume: 100, muted: false, solo: false },
				{ id: 'BusG', name: 'Bus G', volume: 100, muted: false, solo: false },
			],
			headphones: { volume: 100, muted: false },
		},
		outputs: {
			recording: { active: true, paused: true, elapsed_ms: 125_000 },
			streaming: {
				channels: [
					{ channel: 1, status: 'Live', elapsed_ms: 3_661_000 },
					{ channel: 2, status: { Reconnecting: { attempt: 2 } }, elapsed_ms: 5_000 },
					{ channel: 3, status: { Error: 'RTMP refused' }, elapsed_ms: 0 },
				],
			},
			external: { active: false, elapsed_ms: 0 },
			iso_recorder: { active: true, elapsed_ms: 60_000 },
			fullscreen: { active: true, output_2_active: false },
			playlist: { active: false, active_playlist_name: null, current_item_index: 0 },
		},
		replay: {
			recording: true,
			selected_channel: 'a',
			selected_bank: 0,
			channels: [
				{ channel: 'a', playing: true, speed: 0.5, active_camera: 0 },
				{ channel: 'b', playing: false, speed: 1.0, active_camera: 1 },
			],
			events: [],
		},
		dynamic_slots: {
			inputs: { '1': INPUT_1_ID },
			values: ['', '', '', ''],
		},
	}

	if (includeRundown) {
		snapshot.rundown = {
			name: 'Evening News',
			status: 'Running',
			auto_advance_enabled: true,
			active_cue_id: CUE_1_ID,
			next_cue_id: CUE_2_ID,
			cue_elapsed_ms: 45_000,
			cue_remaining_ms: 15_000,
			show_planned_ms: 180_000,
			show_elapsed_ms: 45_000,
			show_variance_ms: -12_000,
			overtime: false,
			fault: false,
			cues: [
				{ id: CUE_1_ID, title: 'Opening', planned_duration_ms: 60_000, skipped: false, advance_mode: 'AutoOnDuration' },
				{ id: CUE_2_ID, title: 'Top Story', planned_duration_ms: 120_000, skipped: false, advance_mode: 'Manual' },
			],
		}
	}

	return snapshot
}

export class MockOpenMixStudio {
	constructor(options = {}) {
		this.auth = options.auth ?? { mode: 'none' }
		this.apiMajor = options.apiMajor ?? 1
		this.apiVersionHeader = options.apiVersionHeader ?? '1'
		this.appVersion = options.appVersion ?? '1.2.0'
		this.capabilities = options.capabilities ?? createBaseCapabilities()
		this.functions = options.functions ?? [
			{ name: 'Cut', category: 'transition', parameters: [] },
			...(this.capabilities.includes('media_cues')
				? [
						{ name: 'JumpToCue', category: 'playback', parameters: [] },
						{ name: 'NextCue', category: 'playback', parameters: [] },
						{ name: 'PreviousCue', category: 'playback', parameters: [] },
					]
				: []),
		]
		this.snapshot = options.snapshot ?? createDefaultSnapshot({ includeRundown: this.capabilities.includes('rundown') })
		this.diagnostics = options.diagnostics ?? {
			app_version: this.appVersion,
			api_version: '1.0',
			uptime_ms: 1000,
			revision: this.snapshot.revision,
			clock_us: this.snapshot.clock_us,
			input_count: this.snapshot.inputs.length,
			active_program_input: this.snapshot.mixes[0].program,
			ws_clients: 0,
			tcp_clients: 0,
			recording_active: this.snapshot.outputs.recording.active,
			iso_active: this.snapshot.outputs.iso_recorder.active,
			streaming_active_channels: 2,
			virtual_camera_active: true,
			replay_recording: this.snapshot.replay.recording,
			replay_playing: true,
			preflight: {
				revision: this.snapshot.revision,
				freshness: 'fresh',
				checks: [{ code: 'disk_low', severity: 'warning', target: 'program_recording', item_id: null, details: {} }],
			},
		}

		this.protectedOutputsConflict = false
		this.runningMacroIds = []
		this.httpRequests = []
		this.dispatchedCommands = []
		this.tcpCommands = []
		this.tcpAuthAttempts = 0
		this.httpAuthFailures = 0

		this.httpServer = null
		this.tcpServer = null
		this.httpPort = 0
		this.tcpPort = 0
		this.tcpSockets = new Set()
	}

	computeTallyString() {
		const program = new Set()
		const preview = new Set()
		if (this.snapshot.mixes[0].program) program.add(this.snapshot.mixes[0].program)
		if (this.snapshot.mixes[0].preview) preview.add(this.snapshot.mixes[0].preview)
		for (const ov of this.snapshot.overlays) {
			if ((ov.state === 'OnAir' || ov.state === 'TransitionIn' || ov.state === 'TransitionOut') && ov.input) {
				program.add(ov.input)
			} else if (ov.state === 'Previewing' && ov.input) {
				preview.add(ov.input)
			}
		}
		return this.snapshot.inputs
			.map((inp) => (program.has(inp.id) ? '1' : preview.has(inp.id) ? '2' : '0'))
			.join('')
	}

	verifyHttpAuth(header) {
		if (this.auth.mode === 'none') return true
		if (!header) return false
		if (this.auth.mode === 'bearer') {
			return header === `Bearer ${this.auth.token}`
		}
		if (this.auth.mode === 'basic') {
			const expected = Buffer.from(`${this.auth.username}:${this.auth.password}`, 'utf8').toString('base64')
			return header === `Basic ${expected}`
		}
		return false
	}

	verifyTcpAuth(cred) {
		if (this.auth.mode === 'none') return true
		if (this.auth.mode === 'bearer') return cred === this.auth.token
		if (this.auth.mode === 'basic') return cred === `${this.auth.username}:${this.auth.password}`
		return false
	}

	async start({ httpPort = 0, tcpPort = 0 } = {}) {
		this.httpServer = http.createServer((req, res) => this.handleHttp(req, res))
		await new Promise((resolve) => this.httpServer.listen(httpPort, '127.0.0.1', resolve))
		this.httpPort = this.httpServer.address().port

		this.tcpServer = net.createServer((socket) => this.handleTcp(socket))
		await new Promise((resolve) => this.tcpServer.listen(tcpPort, '127.0.0.1', resolve))
		this.tcpPort = this.tcpServer.address().port
	}

	async stop() {
		this.dropTcpClients()
		if (this.tcpServer) {
			await new Promise((resolve) => this.tcpServer.close(resolve))
			this.tcpServer = null
		}
		if (this.httpServer) {
			this.httpServer.closeAllConnections?.()
			await new Promise((resolve) => this.httpServer.close(resolve))
			this.httpServer = null
		}
	}

	dropTcpClients() {
		for (const client of this.tcpSockets) {
			try {
				client.socket.destroy()
			} catch {
				// ignore
			}
		}
		this.tcpSockets.clear()
	}

	pushTally(digits) {
		for (const client of this.tcpSockets) {
			if (client.subscribedTally && !client.socket.destroyed) {
				client.socket.write(`TALLY OK ${digits}\r\n`)
			}
		}
	}

	pushActivator(name, slot, value) {
		const wire =
			slot !== null && slot !== undefined
				? `ACTS OK ${name} ${slot} ${value}\r\n`
				: `ACTS OK ${name} ${value}\r\n`
		for (const client of this.tcpSockets) {
			if (client.subscribedActs && !client.socket.destroyed) {
				client.socket.write(wire)
			}
		}
	}

	handleHttp(req, res) {
		const url = new URL(req.url, `http://127.0.0.1:${this.httpPort}`)
		const path = url.pathname
		const method = req.method

		const chunks = []
		req.on('data', (chunk) => chunks.push(chunk))
		req.on('end', () => {
			const rawBody = Buffer.concat(chunks).toString('utf8')
			let parsedBody = null
			if (rawBody) {
				try {
					parsedBody = JSON.parse(rawBody)
				} catch {
					parsedBody = null
				}
			}

			this.httpRequests.push({
				method,
				path,
				headers: { ...req.headers },
				body: parsedBody,
			})

			if (path.startsWith('/api/v1/') && this.apiVersionHeader !== null) {
				res.setHeader('X-OpenMix-Api-Version', this.apiVersionHeader)
			}

			const sendJson = (status, payload, extraHeaders = {}) => {
				res.writeHead(status, { 'Content-Type': 'application/json', ...extraHeaders })
				res.end(JSON.stringify(payload))
			}

			if (!this.verifyHttpAuth(req.headers.authorization)) {
				this.httpAuthFailures++
				const wwwAuth =
					this.auth.mode === 'basic' ? 'Basic realm="OpenMix"' : 'Bearer realm="OpenMix"'
				sendJson(
					401,
					{
						ok: false,
						code: 'Unauthorized',
						message: 'authentication required or invalid credentials',
						error: {
							code: 'Unauthorized',
							message: 'authentication required or invalid credentials',
							field: null,
						},
					},
					{ 'WWW-Authenticate': wwwAuth },
				)
				return
			}

			if (method === 'GET' && path === '/api/v1/version') {
				sendJson(200, {
					app_version: this.appVersion,
					api_version: '1.0',
					api_major: this.apiMajor,
					preset_format: 'openmix-preset',
					preset_schema_version: 1,
					plugin_abi_version: 1,
					protocols: {
						http_json: '1.0',
						legacy_xml: '1.0',
						websocket: '1.0',
						tcp_tally: '1.0',
					},
					capabilities: this.capabilities,
				})
				return
			}

			if (method === 'GET' && path === '/api/v1/functions') {
				sendJson(200, this.functions)
				return
			}

			if (method === 'GET' && (path === '/api/v1/state' || path === '/api/v1/snapshot')) {
				const etag = `"${this.snapshot.revision}"`
				const inm = req.headers['if-none-match']
				if (
					typeof inm === 'string' &&
					inm
						.split(',')
						.some((tag) => tag.trim() === '*' || tag.trim().replace(/^W\//, '') === etag)
				) {
					res.writeHead(304, { ETag: etag, 'Cache-Control': 'no-store' })
					res.end()
					return
				}
				sendJson(200, this.snapshot, { ETag: etag, 'Cache-Control': 'no-store' })
				return
			}

			if (method === 'GET' && path === '/api/v1/diagnostics') {
				sendJson(200, {
					...this.diagnostics,
					revision: this.snapshot.revision,
					tcp_clients: this.tcpSockets.size,
				})
				return
			}

			if (method === 'GET' && path === '/api/v1/macros') {
				const macros = Array.isArray(this.snapshot.automation?.macros)
					? this.snapshot.automation.macros
					: []
				sendJson(
					200,
					{
						macros,
						runtime: {
							running_macro_ids: [...this.runningMacroIds],
							active_run_count: this.runningMacroIds.length,
							last_completed: null,
							total_runs: 0,
						},
					},
					{ 'Cache-Control': 'no-store' },
				)
				return
			}

			if (method === 'POST' && path === '/api/v1/command') {
				if (!req.headers['content-type']?.toLowerCase().startsWith('application/json')) {
					res.writeHead(415)
					res.end()
					return
				}
				this.dispatchedCommands.push({ route: path, body: parsedBody })

				if (this.protectedOutputsConflict) {
					sendJson(409, {
						ok: false,
						code: 'CoreConflict',
						message: 'cannot mutate protected output while live',
						error: {
							code: 'CoreConflict',
							message: 'cannot mutate protected output while live',
							field: null,
						},
					})
					return
				}

				this.snapshot.revision++
				sendJson(200, { ok: true, revision: this.snapshot.revision, events: [] })
				return
			}

			const titleAnimMatch = /^\/api\/v1\/titles\/([^/]+)\/animation$/.exec(path)
			if (method === 'POST' && titleAnimMatch) {
				this.dispatchedCommands.push({
					route: path,
					input: decodeURIComponent(titleAnimMatch[1]),
					body: parsedBody,
				})
				this.snapshot.revision++
				sendJson(200, { ok: true, revision: this.snapshot.revision })
				return
			}

			if (method === 'POST' && path === '/api/v1/outputs/virtual-camera') {
				this.dispatchedCommands.push({ route: path, body: parsedBody })
				this.diagnostics.virtual_camera_active = Boolean(parsedBody?.active)
				sendJson(200, { active: this.diagnostics.virtual_camera_active })
				return
			}

			sendJson(404, {
				ok: false,
				code: 'NotFound',
				message: `Unknown route ${path}`,
				error: { code: 'NotFound', message: `Unknown route ${path}`, field: null },
			})
		})
	}

	handleTcp(socket) {
		const client = {
			socket,
			authenticated: this.auth.mode === 'none',
			failedAuthAttempts: 0,
			subscribedTally: false,
			subscribedActs: false,
			buffer: '',
		}
		this.tcpSockets.add(client)

		socket.write('VERSION OK OpenMix 0.1.0\r\n')

		socket.on('data', (chunk) => {
			client.buffer += chunk.toString('utf8')
			let nl = client.buffer.indexOf('\n')
			while (nl !== -1) {
				const raw = client.buffer.slice(0, nl).replace(/\r$/, '')
				client.buffer = client.buffer.slice(nl + 1)
				this.handleTcpLine(client, raw)
				nl = client.buffer.indexOf('\n')
			}
		})

		socket.on('close', () => {
			this.tcpSockets.delete(client)
		})
	}

	handleTcpLine(client, raw) {
		const line = raw.trim()
		if (!line) return
		this.tcpCommands.push(line)

		const spaceIdx = line.indexOf(' ')
		const verb = (spaceIdx === -1 ? line : line.slice(0, spaceIdx)).toUpperCase()
		const rest = spaceIdx === -1 ? '' : line.slice(spaceIdx + 1)

		if (verb === 'QUIT') {
			client.socket.write('QUIT OK\r\n')
			client.socket.end()
			return
		}

		if (verb === 'AUTH') {
			this.tcpAuthAttempts++
			if (this.verifyTcpAuth(rest)) {
				client.authenticated = true
				client.failedAuthAttempts = 0
				client.socket.write('AUTH OK\r\n')
			} else {
				client.authenticated = false
				client.failedAuthAttempts++
				client.socket.write('AUTH ER Invalid credentials\r\n')
				if (client.failedAuthAttempts >= 3) {
					client.socket.destroy()
				}
			}
			return
		}

		if (!client.authenticated) {
			client.socket.write('ER Authentication required\r\n')
			return
		}

		if (verb === 'VERSION') {
			client.socket.write('VERSION OK OpenMix 0.1.0\r\n')
			return
		}

		if (verb === 'TALLY') {
			client.socket.write(`TALLY OK ${this.computeTallyString()}\r\n`)
			return
		}

		if (verb === 'SUBSCRIBE') {
			const topic = rest.trim().toUpperCase()
			if (topic === 'TALLY') {
				client.subscribedTally = true
				client.socket.write(`SUBSCRIBE OK TALLY\r\nTALLY OK ${this.computeTallyString()}\r\n`)
				return
			}
			if (topic === 'ACTS') {
				// Exact OpenMix semantics: SUBSCRIBE OK ACTS emits NO initial dump (diff-only)
				client.subscribedActs = true
				client.socket.write('SUBSCRIBE OK ACTS\r\n')
				return
			}
			client.socket.write('SUBSCRIBE ER Unknown topic\r\n')
			return
		}

		if (verb === 'UNSUBSCRIBE') {
			const topic = rest.trim().toUpperCase()
			if (topic === 'TALLY') client.subscribedTally = false
			if (topic === 'ACTS') client.subscribedActs = false
			client.socket.write(`UNSUBSCRIBE OK ${topic}\r\n`)
			return
		}

		if (verb === 'ACTS') {
			const parts = rest.trim().split(/\s+/)
			if (parts[0] === 'Recording') {
				client.socket.write(`ACTS OK Recording ${this.snapshot.outputs.recording.active ? 1 : 0}\r\n`)
				return
			}
			client.socket.write('ACTS ER Unknown activator or invalid input slot\r\n')
			return
		}

		client.socket.write(`ER Unknown command\r\n`)
	}
}

export class TestCompanionHost {
	constructor() {
		this.statuses = []
		this.logs = []
		this.actions = {}
		this.feedbacks = {}
		this.variableDefinitions = {}
		this.variableValues = {}
		this.presetStructure = []
		this.presets = {}
		this.feedbackChecks = []
		this.allFeedbackChecks = 0
		this._statusWaiters = []
	}

	get currentStatus() {
		return this.statuses.length > 0 ? this.statuses[this.statuses.length - 1].status : null
	}

	log(level, message) {
		this.logs.push({ level, message })
	}

	updateStatus(status, message) {
		this.statuses.push({ status, message })
		const remaining = []
		for (const waiter of this._statusWaiters) {
			if (waiter.target === status) {
				clearTimeout(waiter.timer)
				waiter.resolve({ status, message })
			} else {
				remaining.push(waiter)
			}
		}
		this._statusWaiters = remaining
	}

	waitForStatus(target, timeoutMs = 3000) {
		if (this.currentStatus === target) {
			return Promise.resolve(this.statuses[this.statuses.length - 1])
		}
		return new Promise((resolve, reject) => {
			const timer = setTimeout(() => {
				this._statusWaiters = this._statusWaiters.filter((w) => w.timer !== timer)
				reject(
					new Error(
						`Timed out waiting for status '${target}'; history: ${this.statuses.map((s) => s.status).join(' -> ')}`,
					),
				)
			}, timeoutMs)
			this._statusWaiters.push({ target, resolve, timer })
		})
	}

	setActionDefinitions(actions) {
		this.actions = actions
	}

	setFeedbackDefinitions(feedbacks) {
		this.feedbacks = feedbacks
	}

	setVariableDefinitions(defs) {
		this.variableDefinitions = defs
	}

	setVariableValues(values) {
		this.variableValues = { ...this.variableValues, ...values }
	}

	setPresetDefinitions(structure, presets) {
		this.presetStructure = structure
		this.presets = presets
	}

	checkAllFeedbacks() {
		this.allFeedbackChecks++
	}

	checkFeedbacks(...ids) {
		this.feedbackChecks.push(ids)
	}

	evalFeedback(feedbackId, options = {}) {
		const def = this.feedbacks[feedbackId]
		if (!def) throw new Error(`Unknown feedback '${feedbackId}'`)
		return Boolean(def.callback({ feedbackId, options }))
	}

	async runAction(actionId, options = {}) {
		const def = this.actions[actionId]
		if (!def) throw new Error(`Unknown action '${actionId}'`)
		return await def.callback({ actionId, options })
	}
}
