'use strict'

const assert = require('node:assert/strict')
const fs = require('node:fs')
const test = require('node:test')
const vm = require('node:vm')

test('the published loader accepts matching platform packages with strict version checks', () => {
  const manifest = require('../package.json')
  const loader = fs.readFileSync(require.resolve('../index.js'), 'utf8')
  // The publish job downloads the binaries and ships the checked-in loader.
  // Resolve only the optional npm package so a local .node cannot mask a stale version.
  for (const target of ['darwin-arm64', 'linux-x64-gnu', 'win32-x64-msvc']) {
    const [platform, arch] = target.split('-')
    const name = `${manifest.name}-${target}`
    const binding = {}
    const module = { exports: {} }
    vm.runInNewContext(loader, {
      module,
      process: { platform, arch, env: { NAPI_RS_ENFORCE_VERSION_CHECK: '1' } },
      require(id) {
        if (id === 'node:fs') return { readFileSync: () => 'glibc' }
        if (id === name) return binding
        if (id === `${name}/package.json`) return { version: manifest.version }
        throw new Error(`Unexpected import: ${id}`)
      },
    })
    assert.equal(module.exports, binding, target)
  }
})

test('runtime entry forwards native config and a normalized plugin ABI', async (context) => {
  const indexPath = require.resolve('../index.js')
  const adapterPath = require.resolve('../js/plugin-adapter.js')
  const entryPath = require.resolve('../js/runtime-entry.js')
  const previousIndex = require.cache[indexPath]
  const previousAdapter = require.cache[adapterPath]
  const previousEntry = require.cache[entryPath]
  const calls = []
  const nativeBinding = {
    async build(config, plugins, sdkPluginDispatch, onLog) {
      calls.push({ operation: 'build', config, plugins, sdkPluginDispatch, onLog })
      return { artifacts: ['entry.hap'], elapsedMs: 1 }
    },
    async check(config, sdkPluginDispatch) {
      calls.push({ operation: 'check', config, sdkPluginDispatch })
    },
    planRolldownPackagePlugins(plugins) {
      return { placements: plugins.map((_, pluginIndex) => ({ pluginIndex })) }
    },
  }
  require.cache[indexPath] = {
    id: indexPath,
    filename: indexPath,
    loaded: true,
    exports: nativeBinding,
  }
  delete require.cache[adapterPath]
  delete require.cache[entryPath]
  context.after(() => {
    if (previousIndex) require.cache[indexPath] = previousIndex
    else delete require.cache[indexPath]
    if (previousAdapter) require.cache[adapterPath] = previousAdapter
    else delete require.cache[adapterPath]
    if (previousEntry) require.cache[entryPath] = previousEntry
    else delete require.cache[entryPath]
  })

  const runtime = require('../js/runtime-entry.js')
  const plugin = { name: 'fixture', transform: (code) => code }
  const result = await runtime.build({ project: '/tmp/app', target: 'hap' }, plugin)

  assert.deepEqual(result.artifacts, ['entry.hap'])
  assert.equal(calls.length, 1)
  assert.deepEqual(calls[0].config, {
    project: '/tmp/app',
    target: 'hap',
    nodeExecutable: process.execPath,
    logLevel: 'info',
  })
  assert.equal(calls[0].config.arktsVersion, undefined, 'the selected product owns the ArkTS default')
  assert.equal(calls[0].plugins.length, 1)
  assert.deepEqual(calls[0].plugins[0].__arkdownPluginHooks, ['transform'])
  assert.equal(typeof calls[0].plugins[0].__arkdownDispatchPluginHook, 'function')
  assert.equal(typeof calls[0].sdkPluginDispatch, 'function')
  assert.equal(typeof calls[0].onLog, 'function')
  await runtime.check({ project: '/tmp/app' })
  assert.equal(calls[1].operation, 'check')
  assert.equal(typeof calls[1].sdkPluginDispatch, 'function')
  assert.equal(runtime.runHvigorCommand, undefined)
  assert.equal(runtime.hvigorVersion, undefined)
})
