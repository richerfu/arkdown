'use strict'

const assert = require('node:assert/strict')
const { spawnSync } = require('node:child_process')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const test = require('node:test')

const enabled = process.env.ARKDOWN_NATIVE_CHECKER_E2E === '1'
const fixture = path.resolve(__dirname, '../../../tests/fixtures/minimal-hap')

for (const flag of ['--module', '-m']) {
  test(`check rejects an unknown module passed with ${flag}`, { skip: !enabled }, () => {
    const cli = path.resolve(__dirname, '../js/arkdown-cli.js')
    const result = spawnSync(
      process.execPath,
      [cli, 'check', '--project', fixture, '--target', 'hap', flag, 'missing_entry'],
      { encoding: 'utf8', timeout: 60000 },
    )
    assert.ifError(result.error)
    assert.equal(result.status, 1, result.stdout + result.stderr)
    assert.match(result.stderr, /module 'missing_entry' does not exist in build-profile\.json5/)
    assert.doesNotMatch(result.stdout + result.stderr, /check passed/)
  })
}

test('check selects the active configuration through JS and the CLI', { skip: !enabled }, async (context) => {
  const { check } = require('../js/runtime-entry')
  const project = fs.mkdtempSync(path.join(os.tmpdir(), 'arkdown-check-config-'))
  context.after(() => fs.rmSync(project, { recursive: true, force: true }))
  fs.cpSync(fixture, project, { recursive: true })
  fs.cpSync(path.resolve(fixture, '../check-configuration'), project, { recursive: true })

  const config = { project, module: 'entry', target: 'hap', product: 'pro', buildTargetName: 'lite', mode: 'release' }
  await check(config)
  await assert.rejects(check({ project }), /Cannot find name 'LiteValue'/)
  await assert.rejects(check({ ...config, product: 'missing' }), /Product 'missing' not found/)
  await assert.rejects(check({ ...config, buildTargetName: 'missing' }), /build target 'missing' is unavailable/)
  await assert.rejects(check({ ...config, mode: 'missing' }), /unsupported build mode 'missing'/)
  await assert.rejects(check({ ...config, target: 'lite' }), /unsupported check target 'lite'/)

  const cli = path.resolve(__dirname, '../js/arkdown-cli.js')
  const result = spawnSync(
    process.execPath,
    [
      cli,
      'check',
      '--project',
      project,
      '--module',
      'entry',
      '--target',
      'hap',
      '--product',
      'pro',
      '--build-target-name',
      'lite',
      '--mode',
      'staging',
    ],
    { encoding: 'utf8', timeout: 60000 },
  )
  assert.ifError(result.error)
  assert.equal(result.status, 1, result.stdout + result.stderr)
  assert.match(result.stderr, /TS2737/)
  assert.doesNotMatch(result.stderr, /LiteValue/)

  fs.unlinkSync(path.join(project, 'entry/src/main/ets/types/lite.d.ts'))
  await assert.rejects(check(config), /custom types validation failed: .*lite/)
})

test(
  'embedded checker reports SDK diagnostics and releases its Node callback host',
  {
    skip: !enabled,
  },
  (context) => {
    const project = fs.mkdtempSync(path.join(os.tmpdir(), 'arkdown-crate-check-'))
    context.after(() => fs.rmSync(project, { recursive: true, force: true }))
    fs.cpSync(fixture, project, { recursive: true })
    fs.writeFileSync(
      path.join(project, 'oh-package.json5'),
      JSON.stringify({
        modelVersion: '6.0.0',
        dependencies: {},
        devDependencies: {},
      }),
    )
    // A leaked ThreadsafeFunction leaves the child alive after the assertions pass.
    // Require natural process exit: a forced test-runner exit would hide that bug.
    const result = spawnSync(
      process.execPath,
      [
        '-e',
        `
    const assert = require('node:assert/strict')
    const fs = require('node:fs')
    const path = require('node:path')
    const { check } = require('./js/runtime-entry')
    const project = process.argv[1]
    const source = path.join(project, 'entry/src/main/ets/pages/Index.ets')
    const original = fs.readFileSync(source, 'utf8')
    ;(async () => {
      await check({ project, module: 'entry' })
      fs.writeFileSync(source, original + '\\nconst embeddedTypeError: number = "wrong";\\n')
      await assert.rejects(check({ project }), /not assignable to type 'number'/)
      fs.writeFileSync(source, original)
      await check({ project })
    })().catch((error) => { console.error(error); process.exitCode = 1 })
  `,
        project,
      ],
      { cwd: path.resolve(__dirname, '..'), encoding: 'utf8', timeout: 60000 },
    )
    assert.equal(result.error, undefined, result.error?.message)
    assert.equal(result.status, 0, result.stdout + result.stderr)
  },
)
