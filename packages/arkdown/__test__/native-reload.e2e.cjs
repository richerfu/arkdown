'use strict'

const assert = require('node:assert/strict')
const { spawn, spawnSync } = require('node:child_process')
const fs = require('node:fs')
const path = require('node:path')
const test = require('node:test')
const { setTimeout: delay } = require('node:timers/promises')

const options = { skip: process.env.ARKDOWN_NATIVE_WATCH_E2E !== '1', timeout: 120000 }

function reloadProject(context, mode) {
  const scratch = path.resolve(__dirname, '../../../target')
  fs.mkdirSync(scratch, { recursive: true })
  const project = fs.mkdtempSync(path.join(scratch, 'arkdown-native-reload-'))
  context.after(() => fs.rmSync(project, { recursive: true, force: true }))
  fs.cpSync(path.resolve(__dirname, '../../../tests/fixtures/minimal-hap'), project, {
    recursive: true,
    filter: (file) => !['build', '.hvigor', 'oh_modules'].includes(path.basename(file)),
  })
  fs.writeFileSync(
    path.join(project, 'oh-package.json5'),
    JSON.stringify({ modelVersion: '6.0.0', dependencies: {}, devDependencies: {} }),
  )
  const config = path.join(project, 'entry/build/config/buildConfig.json')
  const patchConfig = {
    mode,
    oldMapFilePath: 'entry/ide/base',
    changedFileList: 'entry/ide/changedFileList.json',
    patchAbcPath: 'entry/ide/patch',
    removeChangedFileListInSdk: 'true',
  }
  fs.mkdirSync(path.dirname(config), { recursive: true })
  fs.mkdirSync(path.join(project, 'entry/ide'))
  fs.writeFileSync(config, JSON.stringify({ patchConfig }))
  const list = path.join(project, patchConfig.changedFileList)
  function build(action, failure, ...args) {
    const result = spawnSync(
      process.execPath,
      [
        '--expose-gc',
        path.resolve(__dirname, '../js/arkdown-cli.js'),
        'build',
        '--project',
        project,
        '--action',
        action,
        ...args,
      ],
      { encoding: 'utf8', timeout: 30000 },
    )
    assert.ifError(result.error)
    const output = result.stdout + result.stderr
    if (failure) {
      assert.notEqual(result.status, 0, output)
      assert.match(output, failure)
    } else {
      assert.equal(result.status, 0, output)
    }
    return output
  }
  return { project, list, build, config, patchConfig }
}

test(
  'QuickFix rejects removed files before filtering the IDE list and permits a corrected retry',
  options,
  (context) => {
    const { project, list, build } = reloadProject(context, 'coldReload')
    const state = path.join(project, 'entry/build/default/intermediates/patch/default/ets.json')
    for (const [action, modifiedFiles, removedFiles] of [
      ['cold-reload', [], ['pages/Removed.ets']],
      ['prepare-quickfix', ['pages/Renamed.ets', 'pages/Index.ets'], ['pages/Old.ets']],
      ['package-quickfix', [], ['../resources/rawfile/icon.png']],
      ['cold-reload', [], ['../../other/Index.ets']],
    ]) {
      const input = JSON.stringify({ modifiedFiles, removedFiles })
      fs.writeFileSync(list, input)
      const log = build(action, /ARKDOWN_RELOAD_REINSTALL_REQUIRED/)
      assert.ok(log.includes(removedFiles[0]), log)
      assert.doesNotMatch(log, /\.hqf\b/)
      assert.equal(fs.readFileSync(list, 'utf8'), input)
      assert.equal(fs.existsSync(state), false)
    }
    fs.writeFileSync(list, JSON.stringify({ modifiedFiles: [], removedFiles: [] }))
    build('cold-reload')
  },
)

test(
  'one-shot hot reload emits only the current changes and preserves the baseline and ordinary build',
  options,
  (context) => {
    const { project, list, build, config, patchConfig } = reloadProject(context, 'hotReload')
    const source = path.join(project, 'entry/src/main/ets/pages/Index.ets')
    const original = fs.readFileSync(source, 'utf8')
    const base = path.join(project, 'entry/ide/base')
    const patch = path.join(project, 'entry/ide/patch')
    const normal = path.join(project, 'entry/build/default/intermediates/loader_out/default/ets')
    const input = JSON.stringify({ modifiedFiles: ['pages/Index.ets'], removedFiles: [] })
    fs.writeFileSync(list, input)
    build('hot-reload', /ARKDOWN_HOT_RELOAD_UNSUPPORTED/, '--watch')
    build('hot-reload', /ARKDOWN_HOT_RELOAD_UNSUPPORTED/, '--mode', 'release')
    build('hot-reload', /ARKDOWN_HOT_RELOAD_BASELINE_MISSING/)
    const removed = path.join(path.dirname(source), 'Removed.ets')
    fs.writeFileSync(removed, 'export const unused: number = 1\n')
    const baseline = build('hot-reload-baseline')
    fs.unlinkSync(removed)
    assert.match(baseline, /Reload mode: baseline/)
    assert.ok(baseline.includes('entry/ide/base/symbolMap.map'), baseline)
    assert.equal(fs.readFileSync(list, 'utf8'), input)
    const symbols = fs.readFileSync(path.join(base, 'symbolMap.map'))
    const maps = fs.readFileSync(path.join(base, 'sourceMaps.map'))
    assert.ok(symbols.length > 0)
    assert.ok(Object.keys(JSON.parse(maps)).length > 1)
    fs.writeFileSync(list, JSON.stringify({ modifiedFiles: [], removedFiles: ['pages/Removed.ets'] }))
    build('hot-reload', /ARKDOWN_RELOAD_REINSTALL_REQUIRED/)
    fs.writeFileSync(config, JSON.stringify({ patchConfig: { ...patchConfig, mode: 'coldReload' } }))
    build('cold-reload', /ARKDOWN_RELOAD_REINSTALL_REQUIRED/)
    build('hot-reload', /ARKDOWN_HOT_RELOAD_PATCH_MODE/)
    fs.writeFileSync(config, JSON.stringify({ patchConfig }))
    build('assemble')
    const loader = path.join(project, 'entry/build/default/intermediates/loader/default/loader.json')
    const ordinaryLoader = fs.readFileSync(loader)
    const ordinary = fs.readFileSync(path.join(normal, 'modules.abc'))
    const ordinaryMap = fs.readFileSync(path.join(normal, 'sourceMaps.map'))
    let previous = fs.readFileSync(path.join(base, 'modules.abc'))
    for (const [message, changed] of [
      ['first patch', input],
      ['second patch', JSON.stringify({ modifiedFilesV2: [{ filePath: source }], modifiedFiles: ['ignored.ets'] })],
    ]) {
      fs.writeFileSync(source, original.replace('Hello World', message))
      fs.writeFileSync(list, changed)
      const log = build('hot-reload')
      assert.match(log, /Reload mode: hotReload/)
      assert.doesNotMatch(log, /coldReload|watcher started/)
      assert.ok(log.includes('entry/ide/patch/modules.abc'), log)
      assert.ok(log.includes('entry/ide/patch/sourceMaps.map'), log)
      assert.equal(fs.readFileSync(list, 'utf8'), changed)
      const abc = fs.readFileSync(path.join(patch, 'modules.abc'))
      assert.ok(abc.length > 0)
      assert.notDeepEqual(abc, previous)
      previous = abc
      const keys = Object.keys(JSON.parse(fs.readFileSync(path.join(patch, 'sourceMaps.map'))))
      assert.equal(keys.length, 1)
      assert.match(keys[0], /pages\/Index\.(ets|ts)$/)
      assert.deepEqual(fs.readFileSync(path.join(base, 'symbolMap.map')), symbols)
      assert.deepEqual(fs.readFileSync(path.join(base, 'sourceMaps.map')), maps)
      assert.deepEqual(fs.readFileSync(loader), ordinaryLoader)
      assert.deepEqual(fs.readFileSync(path.join(normal, 'modules.abc')), ordinary)
      assert.deepEqual(fs.readFileSync(path.join(normal, 'sourceMaps.map')), ordinaryMap)
    }

    for (const [changes, failure] of [
      [{ modifiedFiles: [] }, /ARKDOWN_HOT_RELOAD_NO_CHANGES/],
      [{ modifiedFiles: ['pages/Index.ets', 'missing.ets'] }, /ARKDOWN_HOT_RELOAD_RESTART_REQUIRED/],
      [{ resources: { rawFile: [{ filePath: 'logo.png' }] } }, /ARKDOWN_HOT_RELOAD_RESTART_REQUIRED/],
      [{ modifiedFiles: ['app.json'] }, /ARKDOWN_HOT_RELOAD_RESTART_REQUIRED/],
      [{ modifiedFiles: ['pages/Index.ets'], removedFiles: ['old.ets'] }, /ARKDOWN_RELOAD_REINSTALL_REQUIRED/],
    ]) {
      fs.writeFileSync(list, JSON.stringify(changes))
      const log = build('hot-reload', failure)
      assert.doesNotMatch(log, /Reload mode:|Build outputs/)
      assert.deepEqual(fs.readFileSync(path.join(patch, 'modules.abc')), previous)
    }
    fs.writeFileSync(list, input)
    fs.writeFileSync(source, original.replace('Hello World', 'retry after failure'))
    build('hot-reload')
    assert.notDeepEqual(fs.readFileSync(path.join(patch, 'modules.abc')), previous)
  },
)

test('an IDE can consume a watcher baseline without replacing its importer state', options, async (context) => {
  const { project, list, config, patchConfig, build } = reloadProject(context, 'hotReload')
  const { build: compile } = require('../js/runtime-entry')
  fs.mkdirSync(path.join(project, patchConfig.oldMapFilePath))
  const watcher = spawn(
    process.execPath,
    [
      '--expose-gc',
      path.resolve(__dirname, '../js/arkdown-cli.js'),
      'build',
      '--project',
      project,
      '--action',
      'hot-reload-build',
    ],
    { env: { ...process.env, ARKDOWN_LOG: 'info', ARKDOWN_LOG_CONSOLE: '1' } },
  )
  let log = ''
  watcher.stdout.on('data', (data) => {
    log += data
  })
  watcher.stderr.on('data', (data) => {
    log += data
  })
  const closed = new Promise((resolve) => watcher.on('close', resolve))
  try {
    const deadline = Date.now() + 45000
    while (!log.includes('session-watcher started')) {
      assert.equal(watcher.exitCode, null, log)
      assert.ok(Date.now() < deadline, log)
      await delay(100)
    }
  } finally {
    watcher.kill('SIGKILL')
    await closed
  }
  const state = path.join(project, 'entry/build/default/intermediates/patch/default/ets.json')
  const initial = fs.readFileSync(state)
  const source = path.join(project, 'entry/src/main/ets/pages/Index.ets')
  fs.writeFileSync(source, fs.readFileSync(source, 'utf8').replace('Hello World', 'from the IDE'))
  fs.writeFileSync(list, JSON.stringify({ modifiedFiles: ['pages/Index.ets'] }))
  const result = await compile({ project, module: 'entry', action: 'hot-reload' })
  assert.equal(result.reloadMode, 'hotReload')
  assert.deepEqual(result.artifacts.map((item) => path.basename(item)).sort(), ['modules.abc', 'sourceMaps.map'])
  assert.deepEqual(fs.readFileSync(state), initial)
  fs.writeFileSync(config, JSON.stringify({ patchConfig: { ...patchConfig, mode: 'coldReload' } }))
  const cold = build('cold-reload')
  assert.match(cold, /Reload mode: coldReload/)
  assert.doesNotMatch(cold, /Reload mode: hotReload/)
})
