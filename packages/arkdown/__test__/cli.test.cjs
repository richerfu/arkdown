'use strict'

const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const test = require('node:test')
const { setTimeout: delay } = require('node:timers/promises')
const { stripVTControlCharacters } = require('node:util')

const { ARKTS_LINTER_RULES, ArkdownPackageCli } = require('../js/arkdown-cli.js')

test('package CLI parses native build options and explicit ArkTS 1.2', () => {
  const cli = new ArkdownPackageCli([], async () => ({ artifacts: [] }))
  const config = cli.parseBuildArgs([
    '--project',
    '/tmp/app',
    '--compile-plugin-path',
    './compile-a.ts',
    '--compile-plugin-path',
    './compile-b.mjs',
    '--arkts-version',
    '1.2',
    '--action',
    'device-test',
    '--analyze',
    'trace',
    '--check-entry',
    '--debug-line',
    '--crossplatform',
    '--ignore-crossplatform-check',
    '--skip-checker',
  ])

  assert.deepEqual(config, {
    project: '/tmp/app',
    compilePluginPath: ['./compile-a.ts', './compile-b.mjs'],
    arktsVersion: '1.2',
    action: 'device-test',
    analyze: 'trace',
    checkEntry: true,
    debugLine: true,
    isCrossplatform: true,
    ignoreCrossplatformCheck: true,
    skipChecker: true,
  })
  assert.equal(cli.parseBuildArgs(['--project', '/tmp/app']).debugLine, undefined)
})

test('package CLI validates typed reload and QuickFix actions', () => {
  const cli = new ArkdownPackageCli([], async () => ({ artifacts: [] }))

  for (const action of ['hot-reload-baseline', 'hot-reload', 'hot-reload-compile', 'hot-reload-build']) {
    assert.equal(cli.parseBuildArgs(['--action', action]).action, action)
  }
  assert.equal(cli.parseBuildArgs(['--action', 'assemble-quickfix']).action, 'assemble-quickfix')
  assert.throws(
    () => cli.parseBuildArgs(['--action', 'CompileArkTS']),
    (error) => error.code === 'INVALID_ARKDOWN_CLI_OPTION',
  )
})

test('package CLI delegates the native build command', async () => {
  const calls = []
  const cli = new ArkdownPackageCli(['build', '--project', '/tmp/app'], async (config) => {
    calls.push(config)
    return { artifacts: [] }
  })

  assert.equal(await cli.run(), 0)
  assert.equal(typeof calls[0].onLog, 'function')
  assert.equal(calls[0].project, '/tmp/app')
})

test('check shares project selection with build and keeps artifact and named targets distinct', async () => {
  const cli = new ArkdownPackageCli([])
  const args = [
    '--project',
    '/tmp/app',
    '-m',
    'entry',
    '--target',
    'hap',
    '--product',
    'pro',
    '--build-target-name',
    'lite',
    '--mode',
    'staging',
  ]
  assert.deepEqual(cli.parseCheckArgs(args), cli.parseBuildArgs(args))
  assert.deepEqual(cli.parseCheckArgs([]), {})
  assert.throws(() => cli.parseCheckArgs(['--target', 'lite']), /hap, hsp, har/)
  for (const option of ['--product', '--build-target-name', '--mode']) {
    assert.throws(() => cli.parseCheckArgs([option]), /requires a value/)
  }
  const { output, streams } = captureOutput()
  assert.equal(await new ArkdownPackageCli(['check', '--help'], {}, streams).run(), 0)
  assert.match(output.stdout, /--product/)
  assert.match(output.stdout, /--build-target-name/)
  assert.match(output.stdout, /--mode[\s\S]+app\.buildModeSet/)
})

test('package CLI delegates native check and clean commands', async () => {
  const calls = []
  const operations = {
    async check(config) {
      calls.push(['check', config])
    },
    async clean(config) {
      calls.push(['clean', config])
    },
  }

  assert.equal(
    await new ArkdownPackageCli(
      ['check', '--project', '/tmp/app', '--module', 'entry', '--crossplatform'],
      operations,
    ).run(),
    0,
  )
  assert.equal(await new ArkdownPackageCli(['clean', '--project', '/tmp/app'], operations).run(), 0)
  assert.deepEqual(calls, [
    ['check', { project: '/tmp/app', module: 'entry', isCrossplatform: true }],
    ['clean', { project: '/tmp/app' }],
  ])
})

test('package CLI rejects removed Hvigor task commands', async () => {
  const cli = new ArkdownPackageCli(['assembleHap'], async () => ({ artifacts: [] }))
  await assert.rejects(
    () => cli.run(),
    (error) => error.code === 'ARKDOWN_CLI_COMMAND_UNSUPPORTED',
  )
})

function captureOutput(tty = false, env = {}, stderrTty = tty) {
  const output = { stdout: '', stderr: '' }
  return {
    output,
    streams: {
      stdout: {
        isTTY: tty,
        write: (line) => {
          output.stdout += line
        },
      },
      stderr: {
        isTTY: stderrTty,
        write: (line) => {
          output.stderr += line
        },
      },
      env,
    },
  }
}

function stage(phase) {
  return {
    level: 'info',
    target: 'arkdown_build::coordinator',
    message: 'build step',
    fields: { source: 'rust_stage', phase, step: 3, total: 6, label: 'Bundling', elapsed_ms: 1234 },
  }
}

test('build logging options accept Vite and Rolldown spelling and reject invalid levels', () => {
  const cli = new ArkdownPackageCli([])
  for (const option of ['--logLevel', '--log-level', '-l']) {
    assert.equal(cli.parseBuildArgs([option, 'debug']).logLevel, 'debug')
  }
  assert.equal(cli.parseBuildArgs(['--logLevel=warn']).logLevel, 'warn')
  assert.deepEqual(cli.parseBuildArgs(['--silent', '--clearScreen', 'false']), {
    logLevel: 'silent',
    clearScreen: false,
  })
  assert.throws(() => cli.parseBuildArgs(['--logLevel', 'verbose']), { code: 'INVALID_ARKDOWN_CLI_OPTION' })
  assert.throws(() => cli.parseBuildArgs(['--clearScreen', 'maybe']), { code: 'INVALID_ARKDOWN_CLI_OPTION' })
})

test('non-terminal build output shows real stages, diagnostics, artifacts and total time', async () => {
  const { output, streams } = captureOutput()
  const cli = new ArkdownPackageCli(
    ['build'],
    async ({ onLog }) => {
      onLog(stage('start'))
      onLog({ level: 'warn', message: 'check warning', fields: { diagnostic: 'source.ts:4', module: 'entry' } })
      onLog(stage('end'))
      return { artifacts: ['entry.hap'], elapsedMs: 2045 }
    },
    streams,
  )
  assert.equal(await cli.run(), 0)
  assert.match(output.stdout, /\[3\/6\] Bundling\.\.\.\n/)
  assert.match(output.stdout, /✓ \[3\/6\] Bundling \(1\.23s\)/)
  assert.match(output.stdout, /entry\.hap\n✓ built in 2\.04s\n/)
  assert.match(output.stderr, /check warning.*diagnostic=source\.ts:4.*module=entry/)
  assert.equal((output.stdout + output.stderr).includes('\x1b'), false)
  assert.equal((output.stdout + output.stderr).includes('\r'), false)
})

test('progress updates in place only on a terminal outside CI', async () => {
  for (const [args, env, dynamic] of [
    [[], {}, true],
    [[], { CI: 'true' }, false],
    [[], { TERM: 'dumb' }, false],
    [['--clearScreen', 'false'], {}, false],
  ]) {
    const { output, streams } = captureOutput(true, env)
    await new ArkdownPackageCli(
      ['build', ...args],
      async (config) => {
        assert.equal(config.clearScreen, undefined, 'terminal settings stay in JavaScript')
        config.onLog(stage('start'))
        config.onLog({ level: 'warn', message: 'warning' })
        config.onLog(stage('end'))
        return { artifacts: [], elapsedMs: 1 }
      },
      streams,
    ).run()
    assert.equal(output.stdout.includes('\r\x1b[2K'), dynamic)
    assert.match(output.stderr, /warning/)
  }
})

test('terminal bars advance only on stage completion and keep running across diagnostics', async () => {
  const { output, streams } = captureOutput(true, { NO_COLOR: '1' })
  await new ArkdownPackageCli(
    ['build'],
    async ({ onLog }) => {
      onLog(stage('start'))
      assert.match(output.stdout, /\| \[======>-------------\] 2\/6 stages \| Bundling/)
      const firstFrame = output.stdout.length
      await delay(125)
      assert.match(output.stdout.slice(firstFrame), /\/ \[======>-------------\] 2\/6 stages \| Bundling/)
      assert.doesNotMatch(output.stdout, /3\/6 stages|%/)
      onLog({ level: 'warn', message: 'warning during bundle' })
      assert.match(output.stderr, /warning during bundle/)
      const afterWarning = output.stdout.length
      await delay(125)
      assert.ok(output.stdout.length > afterWarning, 'progress resumes after a diagnostic')
      onLog(stage('end'))
      assert.match(output.stdout, /✓ \[==========----------\] 3\/6 stages \| Bundling \(1\.23s\)\n/)
      return { artifacts: ['entry.hap'], elapsedMs: 1500 }
    },
    streams,
  ).run()
  const settled = output.stdout
  await delay(125)
  assert.equal(output.stdout, settled, 'completion stops the redraw timer')
  assert.equal(output.stdout.includes('\x1b[36m'), false, 'NO_COLOR keeps the progress bar uncolored')
})

test('failed watch cycles and failed builds stop the bar without advancing the unfinished stage', async () => {
  for (const watch of [false, true]) {
    const { output, streams } = captureOutput(true)
    const result = await new ArkdownPackageCli(
      ['build', ...(watch ? ['--watch'] : [])],
      async ({ onLog }) => {
        onLog({ ...stage('start'), fields: { ...stage('start').fields, step: 6, label: 'Packaging' } })
        if (watch) {
          onLog({ level: 'error', message: 'watch rebuild failed', fields: { error: 'signing failed' } })
          const failed = output.stdout
          await delay(125)
          assert.equal(output.stdout, failed, 'failed watch cycles stop rendering while waiting for changes')
          onLog({ level: 'info', message: 'watch rebuild started' })
          onLog(stage('start'))
          assert.match(stripVTControlCharacters(output.stdout), /2\/6 stages \| Bundling/)
        }
        throw new Error('signing failed')
      },
      streams,
    ).run()
    assert.equal(result, 1)
    const settled = output.stdout
    await delay(125)
    assert.equal(output.stdout, settled, 'build failure releases the redraw timer')
    assert.doesNotMatch(output.stdout, /6\/6 stages/)
    assert.match(output.stderr, /signing failed/)
  }
})

test('terminal progress fits narrow output without wrapping', async () => {
  const { output, streams } = captureOutput(true)
  streams.stdout.columns = 48
  await new ArkdownPackageCli(
    ['build'],
    async ({ onLog }) => {
      const update = stage('start')
      update.fields.label = 'Processing profiles and resources'
      const start = output.stdout.length
      onLog(update)
      const text = stripVTControlCharacters(output.stdout.slice(start))
      assert.ok(text.length < streams.stdout.columns)
      assert.match(text, /2\/6 stages/)
      assert.match(text, /… \(\d+ms\)$/)
      return { artifacts: [], elapsedMs: 1 }
    },
    streams,
  ).run()
})

test('logLevel filters progress and diagnostics while silent failures still exit with one', async () => {
  for (const [level, expected] of [
    ['info', ['info', 'warn', 'error']],
    ['warn', ['warn', 'error']],
    ['error', ['error']],
    ['debug', ['debug', 'info', 'warn', 'error']],
    ['silent', []],
  ]) {
    const { output, streams } = captureOutput()
    const code = await new ArkdownPackageCli(
      ['build', '--logLevel', level],
      async ({ onLog }) => {
        for (const entry of ['debug', 'info', 'warn', 'error']) onLog({ level: entry, message: `event-${entry}` })
        throw new Error('broken package')
      },
      streams,
    ).run()
    assert.equal(code, 1)
    const text = output.stdout + output.stderr
    for (const entry of ['debug', 'info', 'warn', 'error'])
      assert.equal(text.includes(`event-${entry}`), expected.includes(entry))
    if (level === 'silent') assert.equal(text, '')
    else assert.match(output.stderr, /Build failed.*\nerror: broken package/)
  }
})

test('watch builds report artifact completion before the long-lived service resolves', async () => {
  const { output, streams } = captureOutput()
  await new ArkdownPackageCli(
    ['build', '--watch'],
    async ({ onLog }) => {
      onLog({ level: 'info', message: 'build artifact', fields: { artifact: 'entry.hap' } })
      onLog({ level: 'info', message: 'build succeeded', fields: { elapsed_seconds: 1.5 } })
      assert.match(output.stdout, /entry\.hap\n✓ built in 1\.50s/)
      return { artifacts: [], elapsedMs: 1500 }
    },
    streams,
  ).run()
})

test('terminal builds color stages, diagnostics and artifacts while preserving readable text', async () => {
  const { output, streams } = captureOutput(true)
  await new ArkdownPackageCli(
    ['build', '--logLevel', 'debug', '--clearScreen', 'false'],
    async ({ onLog }) => {
      onLog(stage('start'))
      for (const level of ['info', 'debug', 'warn', 'error']) onLog({ level, message: `event-${level}` })
      onLog(stage('end'))
      return { artifacts: ['entry.hap'], elapsedMs: 2045 }
    },
    streams,
  ).run()
  for (const text of [
    '\x1b[36m[3/6] Bundling...\x1b[39m',
    '\x1b[32m✓\x1b[39m',
    '\x1b[90m(1.23s)\x1b[39m',
    '\x1b[36m[arkdown]\x1b[39m event-info',
    '\x1b[90m[arkdown:debug] event-debug\x1b[39m',
    '\x1b[36m\x1b[1mentry.hap\x1b[22m\x1b[39m',
    '\x1b[32m\x1b[1m✓ built in 2.04s\x1b[22m\x1b[39m',
  ])
    assert.ok(output.stdout.includes(text), JSON.stringify(text))
  assert.ok(output.stderr.includes('\x1b[33m[arkdown:warn] event-warn\x1b[39m'))
  assert.ok(output.stderr.includes('\x1b[31m[arkdown:error] event-error\x1b[39m'))
  assert.equal(output.stdout.includes('\r'), false, 'persistent progress can retain color')
})

test('color environment controls keep CI and pipes plain unless explicitly forced', async () => {
  for (const [tty, env, colored] of [
    [false, {}, false],
    [true, { CI: 'true' }, false],
    [true, { TERM: 'dumb' }, false],
    [true, { NO_COLOR: '1' }, false],
    [true, { NO_COLOR: '0' }, false],
    [true, { NO_COLOR: '' }, true],
    [true, { FORCE_COLOR: '0' }, false],
    [false, { FORCE_COLOR: '1' }, true],
    [false, { FORCE_COLOR: '' }, true],
    [true, { CI: 'true', TERM: 'dumb', FORCE_COLOR: '1' }, true],
    [true, { NO_COLOR: '1', FORCE_COLOR: '1' }, false],
  ]) {
    const { output, streams } = captureOutput(tty, env)
    await new ArkdownPackageCli(
      ['build', '--clearScreen', 'false'],
      async ({ onLog }) => {
        onLog(stage('start'))
        onLog({ level: 'warn', message: 'warning' })
        onLog(stage('end'))
        return { artifacts: ['entry.hap'], elapsedMs: 1 }
      },
      streams,
    ).run()
    assert.equal(output.stdout.includes('\x1b['), colored, JSON.stringify({ tty, env }))
    assert.equal(output.stderr.includes('\x1b['), colored, JSON.stringify({ tty, env }))
    assert.equal(output.stdout.includes('\r'), false)
  }
})

test('stdout and stderr color support is detected separately and failures reset every line', async () => {
  for (const [stdoutTty, stderrTty] of [
    [true, false],
    [false, true],
  ]) {
    const { output, streams } = captureOutput(stdoutTty, {}, stderrTty)
    const result = await new ArkdownPackageCli(
      ['build', '--clearScreen', 'false'],
      async () => {
        throw new Error('broken package')
      },
      streams,
    ).run()
    assert.equal(result, 1)
    assert.equal(output.stdout.includes('\x1b[36m'), stdoutTty)
    assert.equal(output.stderr.includes('\x1b[31m'), stderrTty)
    if (stderrTty) {
      assert.ok(output.stderr.startsWith('\x1b[31m✗ Build failed'))
      assert.ok(output.stderr.includes('\x1b[39m\n\x1b[31merror: broken package\x1b[39m\n'))
    }
  }
})

test('final summaries list signed and unsigned packages plus sidecars once with a highlighted heading', async () => {
  const { output, streams } = captureOutput(true)
  const artifacts = ['entry-unsigned.hap', 'mapping/sourceMaps.map', 'entry-signed.hap', 'entry-signed.hap']
  await new ArkdownPackageCli(
    ['build'],
    async ({ onLog }) => {
      for (const artifact of artifacts) onLog({ level: 'info', message: 'build artifact', fields: { artifact } })
      return { artifacts, elapsedMs: 15 }
    },
    streams,
  ).run()
  assert.ok(output.stdout.includes('\x1b[36m\x1b[1mBuild outputs (3):\x1b[22m\x1b[39m'))
  for (const artifact of new Set(artifacts)) {
    assert.equal(output.stdout.split(artifact).length - 1, 1)
    assert.ok(output.stdout.includes(`\x1b[36m\x1b[1m${artifact}\x1b[22m\x1b[39m`))
  }
  assert.equal(output.stdout.split('✓ built in ').length - 1, 1)
})

test('watch summaries accumulate the whole cycle and reset between rebuilds', async () => {
  const { output, streams } = captureOutput()
  await new ArkdownPackageCli(
    ['build', '--watch'],
    async ({ onLog }) => {
      for (const artifacts of [
        ['signed.hap', 'unsigned.hap', 'mapping/sourceMaps.map'],
        ['signed.hap', 'unsigned.hap'],
      ]) {
        const start = output.stdout.length
        onLog({ level: 'info', message: 'watch rebuild started' })
        for (const artifact of artifacts) onLog({ level: 'info', message: 'build artifact', fields: { artifact } })
        assert.equal(output.stdout.slice(start).includes('Build outputs'), false)
        onLog({ level: 'info', message: 'build succeeded', fields: { elapsed_seconds: 1 } })
        const summary = output.stdout.slice(start)
        assert.ok(summary.includes(`Build outputs (${artifacts.length}):`))
        for (const artifact of artifacts) assert.ok(summary.includes(artifact))
        assert.equal(summary.split('✓ built in ').length - 1, 1)
        assert.equal(summary.includes('mapping/sourceMaps.map'), artifacts.length === 3)
      }
      return { artifacts: [], elapsedMs: 1 }
    },
    streams,
  ).run()
})

test('package CLI parses --skip-linter without value and with specific rules', () => {
  const cli = new ArkdownPackageCli([], async () => ({ artifacts: [] }))

  assert.deepEqual(cli.parseBuildArgs(['--skip-linter']), { skipLinter: true })
  assert.deepEqual(cli.parseBuildArgs(['--skip-linter', '--project', '/tmp/app']), {
    skipLinter: true,
    project: '/tmp/app',
  })
  assert.deepEqual(cli.parseBuildArgs(['--skip-linter', 'arkts-no-var']), {
    skipLinter: ['arkts-no-var'],
  })
  assert.deepEqual(cli.parseBuildArgs(['--skip-linter=arkts-no-var,arkts-no-any-unknown']), {
    skipLinter: ['arkts-no-var', 'arkts-no-any-unknown'],
  })
  assert.deepEqual(
    cli.parseBuildArgs([
      '--skip-linter',
      'arkts-no-var',
      '--skip-linter',
      'ARKTS-SENDABLE-TYPEALIAS-DECLARATION',
      '--skip-linter',
      'arkts-no-side-effect-import-in-ts-import-ets',
    ]),
    {
      skipLinter: [
        'arkts-no-var',
        'arkts-sendable-typeAlias-declaration',
        'artkts-no-side-effect-import-in-ts-import-ets',
      ],
    },
  )
  assert.deepEqual(cli.parseBuildArgs(['--skip-linter', 'arkts-no-var', '--skip-linter']), {
    skipLinter: true,
  })
  assert.throws(
    () => cli.parseBuildArgs(['--skip-linter', 'arkts-unknown-rule']),
    (error) => error.code === 'INVALID_ARKDOWN_CLI_OPTION',
  )
  assert.throws(
    () => cli.parseBuildArgs(['--skip-linter=']),
    (error) => error.code === 'INVALID_ARKDOWN_CLI_OPTION',
  )
})

test('arkdown build --help documents --skip-linter and all built-in ArkTS linter rules in sync with Rust', async () => {
  const { output, streams } = captureOutput()
  const code = await new ArkdownPackageCli(['build', '--help'], {}, streams).run()
  assert.equal(code, 0)
  assert.match(output.stdout, /--skip-linter \[rule,\.\.\.\]/)
  assert.match(output.stdout, new RegExp(`Built-in ArkTS Linter Rules \\(${ARKTS_LINTER_RULES.length}\\):`))
  for (const [name, description] of ARKTS_LINTER_RULES) {
    assert.ok(output.stdout.includes(name), `missing rule in help output: ${name}`)
    assert.ok(output.stdout.includes(description), `missing rule description in help output: ${name}`)
  }

  const rustRegistry = fs.readFileSync(
    path.resolve(__dirname, '../../../crates/arkdown-ets-checker/src/linter.rs'),
    'utf8',
  )
  const rustRuleNames = [...rustRegistry.matchAll(/name: "([^"]+)"/g)].map((match) => match[1])
  assert.deepEqual(
    ARKTS_LINTER_RULES.map(([name]) => name),
    rustRuleNames,
  )
})

test('package CLI accepts custom --mode names and documents app.buildModeSet in help', async () => {
  const cli = new ArkdownPackageCli([])
  assert.deepEqual(cli.parseBuildArgs(['--target', 'har', '--mode', 'staging']), {
    target: 'har',
    mode: 'staging',
  })

  const { output, streams } = captureOutput()
  const code = await new ArkdownPackageCli(['build', '--help'], {}, streams).run()
  assert.equal(code, 0)
  assert.match(output.stdout, /app\.buildModeSet/)
})

test('package CLI parses --sign and --no-sign and rejects conflicting flags', async () => {
  const cli = new ArkdownPackageCli([], async () => ({ artifacts: [] }))

  assert.equal(cli.parseBuildArgs([]).signingPolicy, undefined)
  assert.deepEqual(cli.parseBuildArgs(['--no-sign']), { signingPolicy: 'skip' })
  assert.deepEqual(cli.parseBuildArgs(['--sign']), { signingPolicy: 'require' })
  assert.deepEqual(cli.parseBuildArgs(['--sign', '--sign']), { signingPolicy: 'require' })
  assert.deepEqual(cli.parseBuildArgs(['--no-sign', '--no-sign']), { signingPolicy: 'skip' })
  for (const args of [
    ['--sign', '--no-sign'],
    ['--no-sign', '--sign'],
  ]) {
    assert.throws(
      () => cli.parseBuildArgs(args),
      (error) => error.code === 'INVALID_ARKDOWN_CLI_OPTION' && /--sign.*--no-sign/.test(error.message),
    )
  }

  const { output, streams } = captureOutput()
  const code = await new ArkdownPackageCli(['build', '--help'], {}, streams).run()
  assert.equal(code, 0)
  assert.match(output.stdout, /--sign\b/)
  assert.match(output.stdout, /--no-sign\b/)
})

test('build report distinguishes signed and unsigned packages including custom artifactName', async () => {
  const signedRun = captureOutput()
  await new ArkdownPackageCli(
    ['build', '--sign'],
    async (config) => {
      assert.equal(config.signingPolicy, 'require')
      return {
        artifacts: ['mapping/sourceMaps.map', 'my-app-unsigned.hap', 'my-app.hap'],
        artifactDetails: [
          { path: 'mapping/sourceMaps.map', kind: 'sidecar', signingStatus: 'not-applicable', primary: false },
          { path: 'my-app-unsigned.hap', kind: 'hap', signingStatus: 'unsigned', primary: false },
          { path: 'my-app.hap', kind: 'hap', signingStatus: 'signed', primary: true },
        ],
        signingPolicy: 'require',
        signed: true,
        elapsedMs: 120,
      }
    },
    signedRun.streams,
  ).run()
  assert.match(signedRun.output.stdout, /my-app\.hap \[signed\]\n/)
  assert.match(signedRun.output.stdout, /my-app-unsigned\.hap \[unsigned\]\n/)
  assert.match(signedRun.output.stdout, /mapping\/sourceMaps\.map\n/)
  assert.match(signedRun.output.stdout, /Signing: signed\n/)

  const unsignedRun = captureOutput()
  await new ArkdownPackageCli(
    ['build', '--no-sign'],
    async (config) => {
      assert.equal(config.signingPolicy, 'skip')
      return {
        artifacts: ['entry-default-unsigned.hap', 'pack.info'],
        artifactDetails: [
          { path: 'entry-default-unsigned.hap', kind: 'hap', signingStatus: 'unsigned', primary: true },
          { path: 'pack.info', kind: 'sidecar', signingStatus: 'not-applicable', primary: false },
        ],
        signingPolicy: 'skip',
        signed: false,
        elapsedMs: 80,
      }
    },
    unsignedRun.streams,
  ).run()
  assert.match(unsignedRun.output.stdout, /entry-default-unsigned\.hap \[unsigned\]\n/)
  assert.match(unsignedRun.output.stdout, /pack\.info\n/)
  assert.match(unsignedRun.output.stdout, /Signing: unsigned \(skipped via --no-sign\)\n/)

  const watchRun = captureOutput()
  await new ArkdownPackageCli(
    ['build', '--watch', '--no-sign'],
    async ({ onLog }) => {
      onLog({
        level: 'info',
        message: 'build artifact',
        fields: { artifact: 'entry-default-unsigned.hap', signing_status: 'unsigned', kind: 'hap', primary: true },
      })
      onLog({
        level: 'info',
        message: 'build artifact',
        fields: { artifact: 'pack.info', signing_status: 'not-applicable', kind: 'sidecar', primary: false },
      })
      onLog({ level: 'info', message: 'build succeeded', fields: { elapsed_seconds: 0.5 } })
      return { artifacts: [], elapsedMs: 500 }
    },
    watchRun.streams,
  ).run()
  assert.match(watchRun.output.stdout, /entry-default-unsigned\.hap \[unsigned\]\n/)
  assert.match(watchRun.output.stdout, /pack\.info\n/)
  assert.match(watchRun.output.stdout, /Signing: unsigned \(skipped via --no-sign\)\n/)
})
