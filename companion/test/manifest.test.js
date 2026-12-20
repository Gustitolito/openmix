import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const rootDir = path.resolve(__dirname, '..')

test('package.json declares standalone Apache-2.0 ESM @companion-module/base 2.x package', () => {
	const pkg = JSON.parse(fs.readFileSync(path.join(rootDir, 'package.json'), 'utf8'))
	assert.equal(pkg.type, 'module')
	assert.equal(pkg.license, 'Apache-2.0')
	assert.equal(pkg.private, true)
	assert.equal(pkg.dependencies['@companion-module/base'], '2.2.2')
	assert.equal(pkg.main, 'src/main.js')
	assert.equal(pkg.engines.node, '^22.20 || ^26.5')
})

test('companion/manifest.json conforms to Bitfocus Companion API 2.x runtime rules', () => {
	const manifestPath = path.join(rootDir, 'companion', 'manifest.json')
	const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'))

	assert.equal(manifest.type, 'connection')
	assert.equal(manifest.id, 'openmix')
	assert.equal(manifest.name, 'OpenMix')
	assert.equal(manifest.license, 'Apache-2.0')
	assert.equal(manifest.runtime.type, 'node22')
	assert.equal(manifest.runtime.api, 'nodejs-ipc')
	assert.match(manifest.runtime.apiVersion, /^2\./)
	assert.ok(Array.isArray(manifest.legacyIds))
	assert.ok(Array.isArray(manifest.products) && manifest.products.length > 0)
	assert.ok(Array.isArray(manifest.maintainers) && manifest.maintainers.length > 0)

	const resolvedEntrypoint = path.resolve(path.dirname(manifestPath), manifest.runtime.entrypoint)
	assert.equal(fs.existsSync(resolvedEntrypoint), true, `Entrypoint not found: ${resolvedEntrypoint}`)
	assert.equal(fs.existsSync(path.join(rootDir, 'companion', 'HELP.md')), true)
})

test('source modules never open WebSocket /api/v1/ws or /api/v1/ws-ticket transports', () => {
	const srcDir = path.join(rootDir, 'src')
	const files = fs.readdirSync(srcDir).filter((f) => f.endsWith('.js'))
	assert.ok(files.length >= 10)
	for (const file of files) {
		const content = fs.readFileSync(path.join(srcDir, file), 'utf8')
		assert.doesNotMatch(content, /\/api\/v1\/ws\b/, `${file} must not reference /api/v1/ws`)
		assert.doesNotMatch(content, /\/api\/v1\/ws-ticket\b/, `${file} must not reference /api/v1/ws-ticket`)
		assert.doesNotMatch(content, /\brunEntrypoint\s*\(/, `${file} must not call deprecated API 1.x runEntrypoint`)
	}
})

test('src/main.js exports API 2.x default InstanceBase subclass and UpgradeScripts when SDK is installed', async (t) => {
	const sdkPkgPath = path.join(rootDir, 'node_modules', '@companion-module', 'base', 'package.json')
	if (!fs.existsSync(sdkPkgPath)) {
		t.skip('@companion-module/base is not installed yet; install dependencies to run SDK entrypoint test')
		return
	}
	const mod = await import(new URL('../src/main.js', import.meta.url))
	assert.equal(typeof mod.default, 'function')
	assert.ok(Array.isArray(mod.UpgradeScripts))
})
