/**
 * Companion configuration fields, validation, and secret redaction helpers.
 */

import {
	DEFAULT_HOST,
	DEFAULT_HTTP_PORT,
	DEFAULT_POLL_INTERVAL_MS,
	DEFAULT_REQUEST_TIMEOUT_MS,
	DEFAULT_TCP_PORT,
} from './constants.js'

/**
 * Returns Companion API 2.x configuration fields using `secret-text` for credentials.
 */
export function getConfigFields() {
	return [
		{
			type: 'static-text',
			id: 'info',
			width: 12,
			label: 'OpenMix Studio Connection',
			value:
				'Connects using OpenMix HTTP/JSON v1 (:8088) and TCP Tally/Activators (:8099). OpenMix binds to loopback (127.0.0.1) by default unless LAN access is enabled.',
		},
		{
			type: 'textinput',
			id: 'host',
			label: 'Host / IP',
			width: 6,
			default: DEFAULT_HOST,
		},
		{
			type: 'number',
			id: 'httpPort',
			label: 'HTTP API Port',
			width: 3,
			default: DEFAULT_HTTP_PORT,
			min: 1,
			max: 65535,
		},
		{
			type: 'number',
			id: 'tcpPort',
			label: 'TCP Tally/Activators Port',
			width: 3,
			default: DEFAULT_TCP_PORT,
			min: 1,
			max: 65535,
		},
		{
			type: 'dropdown',
			id: 'authMode',
			label: 'Authentication Mode',
			width: 6,
			default: 'none',
			choices: [
				{ id: 'none', label: 'None' },
				{ id: 'bearer', label: 'Bearer Token' },
				{ id: 'basic', label: 'Basic (Username & Password)' },
			],
		},
		{
			type: 'secret-text',
			id: 'bearerToken',
			label: 'Bearer Token',
			width: 6,
			default: '',
			isVisibleExpression: '$(options:authMode) === "bearer"',
		},
		{
			type: 'textinput',
			id: 'basicUsername',
			label: 'Basic Username',
			width: 6,
			default: '',
			isVisibleExpression: '$(options:authMode) === "basic"',
		},
		{
			type: 'secret-text',
			id: 'basicPassword',
			label: 'Basic Password',
			width: 6,
			default: '',
			isVisibleExpression: '$(options:authMode) === "basic"',
		},
		{
			type: 'number',
			id: 'pollIntervalMs',
			label: 'Active Timer Refresh Interval (ms)',
			tooltip: 'Conditional HTTP refresh interval (If-None-Match) while Recording, Streaming, Replay, or Rundown timers are active.',
			width: 6,
			default: DEFAULT_POLL_INTERVAL_MS,
			min: 250,
			max: 10000,
		},
		{
			type: 'number',
			id: 'requestTimeoutMs',
			label: 'HTTP/TCP Handshake Timeout (ms)',
			width: 6,
			default: DEFAULT_REQUEST_TIMEOUT_MS,
			min: 500,
			max: 30000,
		},
	]
}

function hasControlOrLineBreak(value) {
	return /[\r\n\0]/.test(value)
}

function parsePort(raw, fallback) {
	if (raw === undefined || raw === null || raw === '') return fallback
	const n = Number(raw)
	if (!Number.isInteger(n) || n < 1 || n > 65535) return null
	return n
}

function parseBoundedInt(raw, fallback, min, max) {
	if (raw === undefined || raw === null || raw === '') return fallback
	const n = Number(raw)
	if (!Number.isFinite(n)) return null
	const rounded = Math.round(n)
	if (rounded < min || rounded > max) return null
	return rounded
}

/**
 * Normalizes and validates Companion config + secrets objects.
 * Supports reading secret fields from `secrets` (Companion API 2.x) with fallback to `config`
 * for test harnesses or legacy callers.
 */
export function normalizeConfig(rawConfig = {}, rawSecrets = {}) {
	const cfg = rawConfig && typeof rawConfig === 'object' ? rawConfig : {}
	const sec = rawSecrets && typeof rawSecrets === 'object' ? rawSecrets : {}

	const host = typeof cfg.host === 'string' ? cfg.host.trim() : DEFAULT_HOST
	if (!host || /\s/.test(host) || /[/?#@\\]/.test(host) || hasControlOrLineBreak(host)) {
		return { ok: false, error: 'Host must be a valid hostname or IP address without scheme or path.' }
	}

	const httpPort = parsePort(cfg.httpPort, DEFAULT_HTTP_PORT)
	if (httpPort === null) {
		return { ok: false, error: 'HTTP API port must be an integer between 1 and 65535.' }
	}

	const tcpPort = parsePort(cfg.tcpPort, DEFAULT_TCP_PORT)
	if (tcpPort === null) {
		return { ok: false, error: 'TCP port must be an integer between 1 and 65535.' }
	}

	const pollIntervalMs = parseBoundedInt(cfg.pollIntervalMs, DEFAULT_POLL_INTERVAL_MS, 250, 10000)
	if (pollIntervalMs === null) {
		return { ok: false, error: 'Active timer refresh interval must be between 250 and 10000 ms.' }
	}

	const requestTimeoutMs = parseBoundedInt(cfg.requestTimeoutMs, DEFAULT_REQUEST_TIMEOUT_MS, 500, 30000)
	if (requestTimeoutMs === null) {
		return { ok: false, error: 'Request timeout must be between 500 and 30000 ms.' }
	}

	const authMode = typeof cfg.authMode === 'string' ? cfg.authMode.trim().toLowerCase() : 'none'
	if (authMode !== 'none' && authMode !== 'bearer' && authMode !== 'basic') {
		return { ok: false, error: `Unsupported authentication mode: ${authMode}` }
	}

	const bearerToken = String(sec.bearerToken ?? cfg.bearerToken ?? '')
	const basicUsername = String(cfg.basicUsername ?? sec.basicUsername ?? '')
	const basicPassword = String(sec.basicPassword ?? cfg.basicPassword ?? '')

	let auth = { mode: 'none' }
	if (authMode === 'bearer') {
		if (!bearerToken.trim()) {
			return { ok: false, error: 'Bearer authentication requires a non-empty token.' }
		}
		if (hasControlOrLineBreak(bearerToken)) {
			return { ok: false, error: 'Bearer token must not contain line breaks or control characters.' }
		}
		auth = { mode: 'bearer', token: bearerToken.trim() }
	} else if (authMode === 'basic') {
		if (!basicUsername || !basicPassword) {
			return { ok: false, error: 'Basic authentication requires both username and password.' }
		}
		if (basicUsername.includes(':')) {
			return { ok: false, error: 'Basic username must not contain a colon (:).' }
		}
		if (hasControlOrLineBreak(basicUsername) || hasControlOrLineBreak(basicPassword)) {
			return { ok: false, error: 'Basic credentials must not contain line breaks or control characters.' }
		}
		auth = { mode: 'basic', username: basicUsername, password: basicPassword }
	}

	return {
		ok: true,
		config: {
			host,
			httpPort,
			tcpPort,
			pollIntervalMs,
			requestTimeoutMs,
			auth,
		},
	}
}

/**
 * Formats an HTTP Authorization header value for the normalized auth object, or null for `none`.
 */
export function buildHttpAuthHeader(auth) {
	if (!auth || auth.mode === 'none') return null
	if (auth.mode === 'bearer') return `Bearer ${auth.token}`
	if (auth.mode === 'basic') {
		const encoded = Buffer.from(`${auth.username}:${auth.password}`, 'utf8').toString('base64')
		return `Basic ${encoded}`
	}
	return null
}

/**
 * Formats the raw TCP `AUTH` credential payload for OpenMix `:8099`, or null for `none`.
 */
export function buildTcpAuthCredential(auth) {
	if (!auth || auth.mode === 'none') return null
	if (auth.mode === 'bearer') return auth.token
	if (auth.mode === 'basic') return `${auth.username}:${auth.password}`
	return null
}

/**
 * Redacts all known credentials and Authorization/AUTH wire fragments from log or status text.
 */
export function redactSecrets(input, auth) {
	let text = String(input ?? '')
	if (!text) return text

	text = text.replace(/(Authorization\s*:\s*)(?:Bearer|Basic)\s+\S+/gi, '$1[REDACTED]')
	text = text.replace(/\b(AUTH\s+)[^\r\n]+/gi, '$1[REDACTED]')

	if (auth && auth.mode === 'bearer' && auth.token) {
		text = text.split(auth.token).join('[REDACTED]')
	} else if (auth && auth.mode === 'basic') {
		const pair = `${auth.username}:${auth.password}`
		const b64 = Buffer.from(pair, 'utf8').toString('base64')
		if (b64) text = text.split(b64).join('[REDACTED]')
		if (pair) text = text.split(pair).join('[REDACTED]')
		if (auth.password) text = text.split(auth.password).join('[REDACTED]')
	}
	return text
}

/**
 * Formats a host for URL authority placement (wrapping raw IPv6 addresses in brackets).
 */
export function formatHostForUrl(host) {
	const trimmed = String(host ?? '').trim()
	if (trimmed.includes(':') && !trimmed.startsWith('[')) {
		return `[${trimmed}]`
	}
	return trimmed
}
