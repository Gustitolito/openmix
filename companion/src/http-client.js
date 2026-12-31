/**
 * OpenMix HTTP/JSON v1 client (`:8088`).
 * Uses Node.js built-in `node:http` with keep-alive and conditional ETag support.
 */

import http from 'node:http'

import {
	API_VERSION_HEADER,
	DEFAULT_REQUEST_TIMEOUT_MS,
	EXPECTED_API_MAJOR,
} from './constants.js'
import { buildHttpAuthHeader, formatHostForUrl, redactSecrets } from './config.js'

export class OpenMixHttpError extends Error {
	constructor(message, details = {}) {
		super(message)
		this.name = 'OpenMixHttpError'
		this.status = details.status ?? 0
		this.code = details.code ?? 'TransportError'
		this.field = details.field ?? null
		this.isAuthError = Boolean(details.isAuthError)
		this.isConflict = Boolean(details.isConflict)
		this.isTransportError = Boolean(details.isTransportError)
		this.apiVersionHeader = details.apiVersionHeader ?? null
	}
}

function tryParseJson(text) {
	if (!text || !text.trim()) return null
	try {
		return JSON.parse(text)
	} catch {
		return null
	}
}

export class OpenMixHttpClient {
	constructor(config) {
		this.host = config.host
		this.port = config.httpPort
		this.auth = config.auth
		this.timeoutMs = config.requestTimeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS
		this.lastStateEtag = null
		this.agent = new http.Agent({ keepAlive: true, maxSockets: 4 })
		this.inFlight = new Set()
	}

	/**
	 * Clears the cached state ETag (must be called before full reconnect re-seed).
	 */
	resetEtag() {
		this.lastStateEtag = null
	}

	/**
	 * Aborts all in-flight HTTP requests and destroys the keep-alive agent.
	 */
	close() {
		for (const req of this.inFlight) {
			try {
				req.destroy(new Error('Client closed'))
			} catch {
				// Ignore cleanup errors
			}
		}
		this.inFlight.clear()
		this.agent.destroy()
	}

	/**
	 * Low-level HTTP/1.1 JSON request helper.
	 * Never sends Origin headers and enforces strict JSON content types on POST.
	 */
	request(method, path, options = {}) {
		const { body = undefined, headers: extraHeaders = {}, allowNotModified = false } = options
		const authHeader = buildHttpAuthHeader(this.auth)
		const payload = body !== undefined ? JSON.stringify(body) : null
		const hostAuthority = `${formatHostForUrl(this.host)}:${this.port}`

		const headers = {
			Host: hostAuthority,
			Accept: 'application/json',
			...extraHeaders,
		}
		if (authHeader) {
			headers.Authorization = authHeader
		}
		if (payload !== null) {
			headers['Content-Type'] = 'application/json'
			headers['Content-Length'] = Buffer.byteLength(payload, 'utf8')
		}

		return new Promise((resolve, reject) => {
			let settled = false
			const finish = (err, value) => {
				if (settled) return
				settled = true
				this.inFlight.delete(req)
				if (err) reject(err)
				else resolve(value)
			}

			const req = http.request(
				{
					host: this.host.replace(/^\[|\]$/g, ''),
					port: this.port,
					method,
					path,
					headers,
					agent: this.agent,
					timeout: this.timeoutMs,
				},
				(res) => {
					const chunks = []
					res.on('data', (chunk) => chunks.push(chunk))
					res.on('end', () => {
						const status = res.statusCode ?? 0
						const rawText = Buffer.concat(chunks).toString('utf8')
						const apiVersionHeader = res.headers[API_VERSION_HEADER] ?? null
						const etag = typeof res.headers.etag === 'string' ? res.headers.etag : null

						if (status === 304 && allowNotModified) {
							finish(null, {
								status,
								notModified: true,
								etag,
								apiVersionHeader,
								body: null,
							})
							return
						}

						const parsed = tryParseJson(rawText)

						if (status >= 200 && status < 300) {
							finish(null, {
								status,
								notModified: false,
								etag,
								apiVersionHeader,
								body: parsed,
							})
							return
						}

						const appCode = parsed?.error?.code ?? parsed?.code ?? null
						const appField = parsed?.error?.field ?? null
						const appMessage =
							parsed?.error?.message ??
							parsed?.message ??
							(rawText.trim() || `HTTP ${status}`)

						const isAuthError = status === 401 || appCode === 'Unauthorized'
						const isConflict = status === 409 || appCode === 'CoreConflict'
						const code =
							appCode ??
							(status === 401
								? 'Unauthorized'
								: status === 403
									? 'Forbidden'
									: status === 404
										? 'NotFound'
										: status === 409
											? 'CoreConflict'
											: `Http${status}`)

						finish(
							new OpenMixHttpError(
								redactSecrets(`${code}: ${appMessage}`, this.auth),
								{
									status,
									code,
									field: appField,
									isAuthError,
									isConflict,
									isTransportError: false,
									apiVersionHeader,
								},
							),
						)
					})
				},
			)

			this.inFlight.add(req)

			req.on('timeout', () => {
				req.destroy(
					new OpenMixHttpError(`HTTP request timed out after ${this.timeoutMs} ms (${method} ${path})`, {
						code: 'Timeout',
						isTransportError: true,
					}),
				)
			})

			req.on('error', (err) => {
				if (err instanceof OpenMixHttpError) {
					finish(err)
					return
				}
				finish(
					new OpenMixHttpError(
						redactSecrets(`HTTP transport error (${method} ${path}): ${err.message}`, this.auth),
						{
							code: err.code ?? 'TransportError',
							isTransportError: true,
						},
					),
				)
			})

			if (payload !== null) {
				req.write(payload)
			}
			req.end()
		})
	}

	/**
	 * Queries `GET /api/v1/version` and strictly verifies API v1 header and `api_major === 1`.
	 */
	async getVersion() {
		const res = await this.request('GET', '/api/v1/version')
		if (String(res.apiVersionHeader ?? '') !== String(EXPECTED_API_MAJOR)) {
			throw new OpenMixHttpError(
				`Incompatible OpenMix API header: expected ${API_VERSION_HEADER}=${EXPECTED_API_MAJOR}, received ${res.apiVersionHeader ?? 'missing'}`,
				{
					status: res.status,
					code: 'IncompatibleApiVersion',
					apiVersionHeader: res.apiVersionHeader,
				},
			)
		}
		if (!res.body || res.body.api_major !== EXPECTED_API_MAJOR) {
			throw new OpenMixHttpError(
				`Incompatible OpenMix api_major: expected ${EXPECTED_API_MAJOR}, received ${res.body?.api_major}`,
				{
					status: res.status,
					code: 'IncompatibleApiVersion',
					apiVersionHeader: res.apiVersionHeader,
				},
			)
		}
		return res.body
	}

	/**
	 * Optionally queries `GET /api/v1/functions` to inspect registered named functions.
	 */
	async getFunctions() {
		const res = await this.request('GET', '/api/v1/functions')
		return Array.isArray(res.body) ? res.body : []
	}

	/**
	 * Fetches `GET /api/v1/state`, optionally sending `If-None-Match` for conditional reconciliation.
	 */
	async getState({ conditional = true } = {}) {
		const headers = {}
		if (conditional && this.lastStateEtag) {
			headers['If-None-Match'] = this.lastStateEtag
		}
		const res = await this.request('GET', '/api/v1/state', {
			headers,
			allowNotModified: conditional,
		})
		if (res.etag) {
			this.lastStateEtag = res.etag
		}
		if (res.notModified) {
			return { notModified: true, etag: this.lastStateEtag, snapshot: null }
		}
		return { notModified: false, etag: this.lastStateEtag, snapshot: res.body }
	}

	/**
	 * Fetches `GET /api/v1/diagnostics` (including virtual camera status and cached preflight assessment).
	 */
	async getDiagnostics() {
		const res = await this.request('GET', '/api/v1/diagnostics')
		return res.body
	}

	/**
	 * Fetches `GET /api/v1/macros` (saved definitions + live `runtime.running_macro_ids`).
	 */
	async getMacros() {
		const res = await this.request('GET', '/api/v1/macros')
		return res.body
	}

	/**
	 * Dispatches a named function via `POST /api/v1/command` (`kind: "function"`).
	 */
	async executeFunction(fnName, params = {}) {
		const cleanParams = {}
		for (const [key, value] of Object.entries(params)) {
			if (value !== undefined && value !== null && value !== '') {
				cleanParams[key] = String(value)
			}
		}
		const res = await this.request('POST', '/api/v1/command', {
			body: {
				kind: 'function',
				function: fnName,
				params: cleanParams,
			},
		})
		return res.body
	}

	/**
	 * Dispatches a typed `CoreCommand` via `POST /api/v1/command` (`kind: "core"`).
	 */
	async executeCore(command) {
		const res = await this.request('POST', '/api/v1/command', {
			body: {
				kind: 'core',
				command,
			},
		})
		return res.body
	}

	/**
	 * Triggers a Title animation action via `POST /api/v1/titles/{input}/animation`.
	 */
	async triggerTitleAnimation(inputSelector, action) {
		const encoded = encodeURIComponent(String(inputSelector))
		const res = await this.request('POST', `/api/v1/titles/${encoded}/animation`, {
			body: { action },
		})
		return res.body
	}

	/**
	 * Configures Virtual Camera via `POST /api/v1/outputs/virtual-camera`.
	 */
	async setVirtualCamera(active) {
		const res = await this.request('POST', '/api/v1/outputs/virtual-camera', {
			body: { active: Boolean(active) },
		})
		return res.body
	}
}
