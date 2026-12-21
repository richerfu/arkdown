'use strict'

const assert = require('node:assert/strict')
const { spawnSync } = require('node:child_process')
const fs = require('node:fs')
const path = require('node:path')
const test = require('node:test')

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
      [path.resolve(__dirname, '../js/arkdown-cli.js'), 'build', '--project', project, '--action', action, ...args],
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
  return { project, list, build }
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
