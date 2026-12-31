/**
 * OpenMix Companion connection controller.
 * Orchestrates HTTP/JSON v1 + TCP Tally/Activators lifecycle, auth failure lockout prevention,
 * bounded exponential backoff reconnect with jitter, conditional ETag refreshes, and UI updates.
 */

import { getActionDefinitions } from './actions.js'
import { normalizeConfig, redactSecrets } from './config.js'
import {
	DEFAULT_IDLE_POLL_INTERVAL_MS,
	DEFAULT_RECONNECT_MAX_MS,
	DEFAULT_RECONNECT_MIN_MS,
	STATUS,
} from './constants.js'
import { getFeedbackDefinitions } from './feedbacks.js'
import { OpenMixHttpClient, OpenMixHttpError } from './http-client.js'
import { getPresetDefinitions } from './presets.js'
import { StudioState } from './state.js'
import { OpenMixTcpClient } from './tcp-client.js'
import { computeVariableValues, getVariableDefinitions } from './variables.js'

/**
 * Computes bounded exponential backoff with ±25% jitter.
 */
export function computeBackoffDelayMs(
	attempt,
	{
		minMs = DEFAULT_RECONNECT_MIN_MS,
		maxMs = DEFAULT_RECONNECT_MAX_MS,
		random = Math.random,
	} = {},
) {
	const exp = Math.min(maxMs, minMs * Math.pow(2, Math.max(0, attempt)))
	const jitterFactor = 0.75 + 0.5 * Math.max(0, Math.min(1, random()))
	return Math.max(1, Math.round(exp * jitterFactor))
}

export class OpenMixController {
	constructor(hostAdapter, options = {}) {
		this.host = hostAdapter
		this.state = new StudioState()
		this.config = null
		this.http = null
		this.tcp = null

		this.connected = false
		this.destroyed = false
		this.authHalted = false
		this.connectGeneration = 0
		this.reconnectAttempt = 0

		this.reconnectTimer = null
		this.pollTimer = null
		this.refreshDebounceTimer = null
		this.refreshInFlight = false
		this.pendingRefreshAfterInFlight = false
		this.pendingRefreshDiagnostics = false

		this.reconnectMinMs = options.reconnectMinMs ?? DEFAULT_RECONNECT_MIN_MS
		this.reconnectMaxMs = options.reconnectMaxMs ?? DEFAULT_RECONNECT_MAX_MS
		this.idlePollIntervalMs = options.idlePollIntervalMs ?? DEFAULT_IDLE_POLL_INTERVAL_MS
		this.refreshDebounceMs = options.refreshDebounceMs ?? 120
		this.random = options.random ?? Math.random
	}

	log(level, message) {
		const sanitized = redactSecrets(message, this.config?.auth)
		this.host.log(level, sanitized)
	}

	setStatus(status, message = '') {
		const sanitized = message ? redactSecrets(message, this.config?.auth) : undefined
		this.host.updateStatus(status, sanitized)
	}

	/**
	 * Initializes or reconfigures the controller with Companion `config` and `secrets`.
	 * Resets any prior `AuthenticationFailure` halt so updated credentials are tried fresh.
	 */
	async configure(rawConfig, rawSecrets = {}) {
		this.destroyed = false
		this.teardownConnections()
		this.authHalted = false
		this.reconnectAttempt = 0

		const normalized = normalizeConfig(rawConfig, rawSecrets)
		this.state.reset(normalized.config?.auth)
		if (!normalized.ok) {
			this.config = null
			this.registerDefinitions()
			this.setStatus(STATUS.BadConfig, normalized.error)
			this.log('error', `Invalid configuration: ${normalized.error}`)
			return
		}

		this.config = normalized.config
		this.registerDefinitions()
		await this.startConnection()
	}

	/**
	 * Tears down sockets, HTTP requests, and timers cleanly.
	 */
	destroy() {
		this.destroyed = true
		this.teardownConnections()
	}

	teardownConnections() {
		this.connectGeneration++
		this.connected = false
		this.clearTimers()

		if (this.tcp) {
			this.tcp.removeAllListeners()
			this.tcp.close({ sendQuit: true })
			this.tcp = null
		}
		if (this.http) {
			this.http.close()
			this.http = null
		}
	}

	clearTimers() {
		if (this.reconnectTimer) {
			clearTimeout(this.reconnectTimer)
			this.reconnectTimer = null
		}
		if (this.pollTimer) {
			clearTimeout(this.pollTimer)
			this.pollTimer = null
		}
		if (this.refreshDebounceTimer) {
			clearTimeout(this.refreshDebounceTimer)
			this.refreshDebounceTimer = null
		}
	}

	/**
	 * Registers Actions, Feedbacks, Variables, and Presets (presets last, per Companion API 2.x).
	 */
	registerDefinitions() {
		this.host.setActionDefinitions(getActionDefinitions(this))
		this.host.setFeedbackDefinitions(getFeedbackDefinitions(this.state))
		this.host.setVariableDefinitions(getVariableDefinitions(this.state))
		const { structure, presets } = getPresetDefinitions(this.state)
		this.host.setPresetDefinitions(structure, presets)
		this.updateVariables()
		this.checkAllFeedbacks()
	}

	updateVariables() {
		const values = computeVariableValues(this.state)
		for (const id of Object.keys(values)) {
			values[id] = redactSecrets(values[id], this.config?.auth)
		}
		this.host.setVariableValues(values)
	}

	checkAllFeedbacks() {
		this.host.checkAllFeedbacks()
	}

	checkFeedbacks(...ids) {
		if (ids.length === 0) return
		this.host.checkFeedbacks(...ids)
	}

	/**
	 * Connects HTTP/JSON v1 + TCP Tally/Activators, seeds state, and transitions to `Ok`.
	 */
	async startConnection() {
		if (this.destroyed || !this.config || this.authHalted) return

		const generation = ++this.connectGeneration
		this.connected = false
		this.state.hasTcpTally = false
		this.clearTimers()

		if (this.tcp) {
			this.tcp.removeAllListeners()
			this.tcp.close({ sendQuit: false })
			this.tcp = null
		}
		if (this.http) {
			this.http.close()
			this.http = null
		}

		this.setStatus(STATUS.Connecting, 'Connecting to OpenMix Studio...')
		const httpClient = new OpenMixHttpClient(this.config)
		this.http = httpClient

		try {
			// 1. Verify API v1 contract & capabilities over HTTP
			const version = await httpClient.getVersion()
			if (generation !== this.connectGeneration || this.destroyed) return

			let functions = []
			try {
				functions = await httpClient.getFunctions()
			} catch (err) {
				if (err instanceof OpenMixHttpError && err.isAuthError) {
					throw err
				}
				// Tolerate older or minimal servers if /functions is unavailable
				this.log('debug', `Optional /api/v1/functions lookup skipped: ${err.message}`)
			}
			if (generation !== this.connectGeneration || this.destroyed) return

			this.state.setVersionInfo(version, functions)

			// 2. Establish TCP Tally/Activators subscription and buffer any frames arriving during HTTP seed
			const earlyEvents = []
			let seeding = true
			const tcpClient = new OpenMixTcpClient(this.config)
			this.tcp = tcpClient

			await new Promise((resolve, reject) => {
				let settled = false
				const finish = (err) => {
					if (settled) return
					settled = true
					if (err) reject(err)
					else resolve()
				}

				tcpClient.on('tally', (digits) => {
					if (generation !== this.connectGeneration) return
					if (seeding) {
						earlyEvents.push({ type: 'tally', digits })
					} else {
						this.handleTallyUpdate(digits)
					}
				})

				tcpClient.on('activator', (act) => {
					if (generation !== this.connectGeneration) return
					if (seeding) {
						earlyEvents.push({ type: 'activator', act })
					} else {
						this.handleActivatorUpdate(act)
					}
				})

				tcpClient.on('protocol_error', (err) => {
					if (generation !== this.connectGeneration) return
					this.log('warn', `TCP protocol warning: ${err.message}`)
				})

				tcpClient.on('auth_error', (err) => {
					if (generation !== this.connectGeneration) return
					const authErr = new OpenMixHttpError(err.message, {
						status: 401,
						code: 'Unauthorized',
						isAuthError: true,
					})
					if (!settled) {
						finish(authErr)
					} else {
						this.handleAuthFailure(authErr.message)
					}
				})

				tcpClient.on('transport_error', (err) => {
					if (generation !== this.connectGeneration) return
					if (!settled) {
						finish(err)
					} else {
						this.handleTransportLoss(`TCP transport error: ${err.message}`)
					}
				})

				tcpClient.on('disconnected', () => {
					if (generation !== this.connectGeneration) return
					if (!settled) {
						finish(new Error('TCP connection closed during handshake'))
					} else {
						this.handleTransportLoss('TCP connection closed')
					}
				})

				tcpClient.on('ready', () => {
					finish(null)
				})

				tcpClient.connect()
			})

			if (generation !== this.connectGeneration || this.destroyed) return

			// 3. Seed authoritative state, diagnostics, and optional macros runtime unconditionally over HTTP
			httpClient.resetEtag()
			const [stateRes, diagRes, macrosRes] = await Promise.all([
				httpClient.getState({ conditional: false }),
				httpClient.getDiagnostics().catch((err) => {
					if (err instanceof OpenMixHttpError && err.isAuthError) throw err
					this.log('warn', `Diagnostics fetch warning: ${err.message}`)
					return null
				}),
				this.state.supportsMacros()
					? httpClient.getMacros().catch((err) => {
							if (err instanceof OpenMixHttpError && err.isAuthError) throw err
							this.log('warn', `Macros fetch warning: ${err.message}`)
							return null
						})
					: Promise.resolve(null),
			])

			if (generation !== this.connectGeneration || this.destroyed) return

			if (stateRes.snapshot) {
				this.state.applySnapshot(stateRes.snapshot)
			}
			if (diagRes) {
				this.state.applyDiagnostics(diagRes)
			}
			if (macrosRes?.runtime) {
				this.state.applyMacrosRuntime(macrosRes.runtime)
			}

			// 4. Replay buffered TCP tally & activator frames on top of the HTTP seed
			seeding = false
			for (const item of earlyEvents) {
				if (item.type === 'tally') {
					this.state.applyTally(item.digits)
				} else if (item.type === 'activator') {
					this.state.applyActivator(item.act.name, item.act.slot, item.act.value)
				}
			}

			this.connected = true
			this.reconnectAttempt = 0
			this.registerDefinitions()
			this.setStatus(STATUS.Ok)
			this.log(
				'info',
				`Connected to OpenMix ${version.app_version ?? ''} (API v${version.api_version ?? '1.0'})`,
			)
			this.scheduleNextPoll()
		} catch (err) {
			if (generation !== this.connectGeneration || this.destroyed) return

			if (err instanceof OpenMixHttpError && err.isAuthError) {
				this.handleAuthFailure(err.message)
				return
			}

			this.handleTransportLoss(err?.message ?? String(err))
		}
	}

	/**
	 * Immediately transitions to `AuthenticationFailure` and halts retries until config changes.
	 */
	handleAuthFailure(reason) {
		this.authHalted = true
		this.connected = false
		this.clearTimers()
		if (this.tcp) {
			this.tcp.removeAllListeners()
			this.tcp.close({ sendQuit: false })
			this.tcp = null
		}
		if (this.http) {
			this.http.close()
			this.http = null
		}
		this.setStatus(STATUS.AuthenticationFailure, 'Authentication failed; update credentials to retry')
		this.log('error', `Authentication failed (automatic retries halted): ${reason}`)
	}

	/**
	 * Handles TCP or HTTP transport loss: marks disconnected and schedules exponential backoff reconnect.
	 */
	handleTransportLoss(reason) {
		if (this.destroyed || this.authHalted) return
		this.connected = false
		this.clearTimers()

		if (this.tcp) {
			this.tcp.removeAllListeners()
			this.tcp.close({ sendQuit: false })
			this.tcp = null
		}
		if (this.http) {
			this.http.close()
			this.http = null
		}

		this.setStatus(STATUS.ConnectionFailure, reason)
		this.log('warn', `Connection lost: ${reason}`)

		const delayMs = computeBackoffDelayMs(this.reconnectAttempt, {
			minMs: this.reconnectMinMs,
			maxMs: this.reconnectMaxMs,
			random: this.random,
		})
		this.reconnectAttempt++
		this.log('debug', `Scheduling reconnect attempt #${this.reconnectAttempt} in ${delayMs} ms`)
		this.reconnectTimer = setTimeout(() => {
			this.reconnectTimer = null
			void this.startConnection()
		}, delayMs)
	}

	handleTallyUpdate(digits) {
		const res = this.state.applyTally(digits)
		this.updateVariables()
		if (res.feedbackIds.length > 0) {
			this.checkFeedbacks(...res.feedbackIds)
		}
		if (res.needsHttpRefresh) {
			this.scheduleConditionalRefresh()
		}
	}

	handleActivatorUpdate(act) {
		const res = this.state.applyActivator(act.name, act.slot, act.value)
		if (!res.changed && !res.needsHttpRefresh) return
		this.updateVariables()
		if (res.feedbackIds.length > 0) {
			this.checkFeedbacks(...res.feedbackIds)
		}
		if (res.needsHttpRefresh) {
			this.scheduleConditionalRefresh()
		}
	}

	scheduleConditionalRefresh({ includeDiagnostics = false } = {}) {
		if (!this.connected || this.destroyed) return
		if (this.refreshDebounceTimer) {
			if (includeDiagnostics) this.pendingRefreshDiagnostics = true
			return
		}
		this.pendingRefreshDiagnostics = Boolean(includeDiagnostics)
		this.refreshDebounceTimer = setTimeout(() => {
			this.refreshDebounceTimer = null
			const withDiag = this.pendingRefreshDiagnostics
			this.pendingRefreshDiagnostics = false
			void this.refreshStateConditional({ includeDiagnostics: withDiag })
		}, this.refreshDebounceMs)
	}

	scheduleNextPoll() {
		if (this.pollTimer) {
			clearTimeout(this.pollTimer)
			this.pollTimer = null
		}
		if (!this.connected || this.destroyed || !this.config) return

		const interval = this.state.hasActiveTimers()
			? this.config.pollIntervalMs
			: Math.max(this.config.pollIntervalMs, this.idlePollIntervalMs)

		this.pollTimer = setTimeout(async () => {
			this.pollTimer = null
			if (!this.connected || this.destroyed) return
			await this.refreshStateConditional({ includeDiagnostics: true })
			this.scheduleNextPoll()
		}, interval)
	}

	/**
	 * Performs a conditional HTTP `GET /api/v1/state` (`If-None-Match`) and optional diagnostics fetch.
	 */
	async refreshStateConditional({ includeDiagnostics = false } = {}) {
		if (!this.connected || !this.http || this.destroyed) return
		if (this.refreshInFlight) {
			this.pendingRefreshAfterInFlight = true
			return
		}

		const generation = this.connectGeneration
		this.refreshInFlight = true
		try {
			const stateRes = await this.http.getState({ conditional: true })
			if (generation !== this.connectGeneration || this.destroyed) return

			let structureChanged = false
			let updated = false
			if (!stateRes.notModified && stateRes.snapshot) {
				const applied = this.state.applySnapshot(stateRes.snapshot)
				structureChanged = applied.structureChanged
				updated = true
			}

			if (includeDiagnostics) {
				const diag = await this.http.getDiagnostics()
				if (generation !== this.connectGeneration || this.destroyed) return
				this.state.applyDiagnostics(diag)
				updated = true
			}

			if (this.state.supportsMacros()) {
				const macrosRes = await this.http.getMacros().catch((err) => {
					if (err instanceof OpenMixHttpError && err.isAuthError) throw err
					this.log('debug', `Macros runtime poll skipped: ${err.message}`)
					return null
				})
				if (generation !== this.connectGeneration || this.destroyed) return
				if (macrosRes && typeof macrosRes === 'object') {
					if (Array.isArray(macrosRes.macros)) {
						const prevSig = this.state.macros.list.map((m) => `${m.id}:${m.name}`).join('|')
						this.state.applyMacrosSnapshot({ macros: macrosRes.macros })
						const nextSig = this.state.macros.list.map((m) => `${m.id}:${m.name}`).join('|')
						if (prevSig !== nextSig) structureChanged = true
					}
					if (macrosRes.runtime && this.state.applyMacrosRuntime(macrosRes.runtime)) {
						updated = true
					}
				}
			}

			if (structureChanged) {
				this.registerDefinitions()
			} else if (updated) {
				this.updateVariables()
				this.checkAllFeedbacks()
			}
		} catch (err) {
			if (generation !== this.connectGeneration || this.destroyed) return
			if (err instanceof OpenMixHttpError && err.isAuthError) {
				this.handleAuthFailure(err.message)
				return
			}
			if (err instanceof OpenMixHttpError && err.isTransportError) {
				this.handleTransportLoss(err.message)
				return
			}
			this.log('warn', `Conditional state refresh failed: ${err?.message ?? String(err)}`)
		} finally {
			this.refreshInFlight = false
			if (this.pendingRefreshAfterInFlight && this.connected && !this.destroyed) {
				this.pendingRefreshAfterInFlight = false
				this.scheduleConditionalRefresh()
			}
		}
	}

	/**
	 * Dispatches a user button action over HTTP.
	 * Never queues or replays actions while disconnected.
	 * Handles `CoreConflict` (protected outputs) cleanly without crashing or disconnecting.
	 */
	async dispatchAction(actionName, executor, { refreshAfter = false, refreshDiagnostics = false } = {}) {
		if (!this.connected || !this.http) {
			this.log('warn', `Not connected to OpenMix; ignoring action '${actionName}' (not queued).`)
			return { ok: false, ignored: true }
		}

		try {
			const result = await executor()
			if (refreshAfter || refreshDiagnostics) {
				this.scheduleConditionalRefresh({ includeDiagnostics: refreshDiagnostics })
			}
			return { ok: true, result }
		} catch (err) {
			if (err instanceof OpenMixHttpError) {
				if (err.isAuthError) {
					this.handleAuthFailure(err.message)
					return { ok: false, code: err.code }
				}
				if (err.isConflict || err.code === 'CoreConflict') {
					this.log(
						'warn',
						`Action '${actionName}' rejected by OpenMix live-output protection (${err.code}): ${err.message}`,
					)
					return { ok: false, code: err.code, conflict: true }
				}
				if (err.isTransportError) {
					this.handleTransportLoss(err.message)
					return { ok: false, code: err.code }
				}
				this.log('warn', `Action '${actionName}' failed (${err.code}): ${err.message}`)
				return { ok: false, code: err.code }
			}
			this.log('error', `Unexpected error during action '${actionName}': ${err?.message ?? String(err)}`)
			return { ok: false, code: 'UnexpectedError' }
		}
	}
}
