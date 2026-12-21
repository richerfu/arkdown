#!/usr/bin/env node

const packageManifest = require('../package.json')
const { TerminalColors } = require('./build-logger.js')

const PROJECT_VALUE_OPTIONS = new Map([
  ['--project', 'project'],
  ['--target', 'target'],
  ['--mode', 'mode'],
  ['--module', 'module'],
  ['-m', 'module'],
  ['--product', 'product'],
  ['--build-target-name', 'buildTargetName'],
])
const BUILD_VALUE_OPTIONS = new Map([
  ...PROJECT_VALUE_OPTIONS,
  ['--action', 'action'],
  ['--analyze', 'analyze'],
  ['--build-version', 'buildVersion'],
  ['--arkts-version', 'arktsVersion'],
  ['--scope', 'scope'],
  ['--ohos-test-coverage', 'ohosTestCoverage'],
  ['--coverage-path-filter', 'coveragePathFilter'],
  ['--coverage-mode', 'coverageMode'],
  ['--unit-test-replace-page', 'unitTestReplacePage'],
  ['--cache-file', 'cacheFile'],
  ['--logLevel', 'logLevel'],
  ['--log-level', 'logLevel'],
  ['-l', 'logLevel'],
])
const BUILD_FLAG_OPTIONS = new Map([
  ['--watch', 'watch'],
  ['--preview', 'preview'],
  ['--check-entry', 'checkEntry'],
  ['--debug-line', 'debugLine'],
  ['--coverage', 'coverage'],
  ['--ohos-debug-asan', 'ohosDebugAsan'],
  ['--ohos-enable-hwasan', 'ohosEnableHwasan'],
  ['--ohos-enable-tsan', 'ohosEnableTsan'],
  ['--ohos-enable-ubsan', 'ohosEnableUbsan'],
  ['--ohos-enable-binxo', 'ohosEnableBinxo'],
  ['--enable-zig', 'enableZig'],
  ['--disable-abc-cache', 'disableAbcCache'],
  ['--crossplatform', 'isCrossplatform'],
  ['--ignore-crossplatform-check', 'ignoreCrossplatformCheck'],
  ['--skip-checker', 'skipChecker'],
  ['--cache', 'cache'],
])
const BUILD_APPEND_OPTIONS = new Map([
  ['--hvigor-plugin-file', 'hvigorPluginFile'],
  ['--compile-plugin-path', 'compilePluginPath'],
])

const ARKTS_LINTER_RULES = Object.freeze([
  ['arkts-no-any-unknown', 'Use explicit types instead of "any", "unknown"'],
  ['arkts-no-symbol', '"Symbol()" API is not supported'],
  ['arkts-no-untyped-obj-literals', 'Object literal must correspond to some explicitly declared class or interface'],
  ['arkts-no-noninferrable-arr-literals', 'Array literals must contain elements of only inferrable types'],
  ['arkts-identifiers-as-prop-names', 'Objects with property names that are not identifiers are not supported'],
  ['arkts-no-type-query', '"typeof" operator is allowed only in expression contexts'],
  ['arkts-no-is', 'Type guarding is supported with "instanceof" and "as"'],
  ['arkts-no-destruct-params', 'Destructuring parameter declarations are not supported'],
  ['arkts-no-generators', 'Generator functions are not supported'],
  ['arkts-no-decl-merging', 'Declaration merging is not supported'],
  ['arkts-no-enum-merging', '"enum" declaration merging is not supported'],
  ['arkts-extends-only-class', 'Interfaces cannot extend classes'],
  ['arkts-no-indexed-signatures', 'Indexed signatures are not supported'],
  ['arkts-no-with', '"with" statement is not supported'],
  ['arkts-limited-throw', '"throw" statements cannot accept values of arbitrary types'],
  ['arkts-no-aliases-by-index', 'Indexed access types are not supported'],
  ['arkts-no-for-in', '"for .. in" is not supported'],
  ['arkts-no-in', '"in" operator is not supported'],
  ['arkts-no-func-expressions', 'Use arrow functions instead of function expressions'],
  ['arkts-no-intersection-types', 'Use inheritance instead of intersection types'],
  ['arkts-no-obj-literals-as-types', 'Object literals cannot be used as type declarations'],
  ['arkts-no-comma-outside-loops', 'The comma operator "," is supported only in "for" loops'],
  ['arkts-no-implicit-return-types', 'Function return type inference is limited'],
  ['arkts-no-class-literals', 'Class literals are not supported'],
  ['arkts-no-destruct-assignment', 'Destructuring assignment is not supported'],
  ['arkts-no-destruct-decls', 'Destructuring variable declarations are not supported'],
  ['arkts-no-var', 'Use "let" instead of "var"'],
  ['arkts-no-types-in-catch', 'Type annotation in catch clause is not supported'],
  ['arkts-no-delete', '"delete" operator is not supported'],
  ['arkts-unique-names', 'Use unique names for types and namespaces.'],
  ['arkts-no-polymorphic-unops', 'Unary operators "+", "-" and "~" work only on numbers'],
  ['arkts-no-ctor-signatures-type', 'Use "class" instead of a type with constructor signature'],
  ['arkts-no-ctor-signatures-iface', 'Construct signatures are not supported in interfaces'],
  ['arkts-no-ctor-signatures-funcs', 'Constructor function type is not supported'],
  ['arkts-no-call-signatures', 'Use "class" instead of a type with call signature'],
  ['arkts-as-casts', 'Only "as T" syntax is supported for type casts'],
  ['arkts-no-private-identifiers', 'Private "#" identifiers are not supported'],
  ['arkts-no-nested-funcs', 'Nested functions are not supported'],
  ['arkts-no-conditional-types', 'Conditional types are not supported'],
  ['arkts-no-mapped-types', 'Mapped type expression is not supported'],
  ['arkts-no-ns-as-obj', 'Namespaces cannot be used as objects'],
  ['arkts-no-classes-as-obj', 'Classes cannot be used as objects'],
  ['arkts-no-ns-statements', 'Non-declaration statements in namespaces are not supported'],
  ['arkts-no-standalone-this', 'Using "this" inside stand-alone functions is not supported'],
  ['arkts-no-props-by-index', 'Indexed access is not supported for fields'],
  ['arkts-no-jsx', 'JSX expressions are not supported'],
  [
    'arkts-no-enum-mixed-types',
    'Enumeration members can be initialized only with compile time expressions of the same type',
  ],
  ['arkts-implements-only-iface', 'Classes cannot be specified in "implements" clause'],
  ['arkts-no-method-reassignment', 'Reassigning object methods is not supported'],
  ['arkts-no-multiple-static-blocks', 'Only one static block is supported'],
  ['arkts-no-typing-with-this', 'Type notation using "this" is not supported'],
  ['arkts-no-extend-same-prop', 'Interface can not extend interfaces with the same method'],
  ['arkts-no-structural-typing', 'Structural typing is not supported'],
  ['arkts-no-export-assignment', '"export = ..." assignment is not supported'],
  ['arkts-no-require', '"require" and "import" assignment are not supported'],
  ['arkts-no-inferred-generic-params', 'Type inference in case of generic function calls is limited'],
  ['arkts-no-ctor-prop-decls', 'Declaring fields in "constructor" is not supported'],
  ['arkts-instanceof-ref-types', '"instanceof" operator is partially supported'],
  ['arkts-no-ambient-decls', 'Ambient module declaration is not supported'],
  ['arkts-no-module-wildcards', 'Wildcards in module names are not supported'],
  ['arkts-no-umd', 'Universal module definitions (UMD) are not supported'],
  ['arkts-no-new-target', '"new.target" is not supported'],
  ['arkts-no-definite-assignment', 'Definite assignment assertions are not supported'],
  ['arkts-no-prototype-assignment', 'Prototype assignment is not supported'],
  ['arkts-no-globalthis', '"globalThis" is not supported'],
  ['arkts-no-utility-types', 'Some of utility types are not supported'],
  ['arkts-no-func-props', 'Declaring properties on functions is not supported'],
  ['arkts-no-func-apply-call', "'Function.apply', 'Function.call' are not supported"],
  ['arkts-no-func-bind', "'Function.bind' is not supported"],
  ['arkts-no-as-const', '"as const" assertions are not supported'],
  ['arkts-no-import-assertions', 'Import assertions are not supported'],
  [
    'arkts-no-spread',
    'It is possible to spread only arrays or classes derived from arrays into the rest parameter or array literals',
  ],
  ['arkts-limited-stdlib', 'Usage of standard library is restricted'],
  ['arkts-strict-typing-required', 'Switching off type checks with in-place comments is not allowed'],
  ['arkts-no-misplaced-imports', '"import" statements after other statements are not allowed'],
  ['arkts-limited-esobj', "Usage of 'ESObject' type is restricted"],
  ['arkts-sendable-class-inheritance', 'The inheritance for "Sendable" classes is limited'],
  ['arkts-sendable-prop-types', 'Properties in "Sendable" classes and interfaces must have a Sendable data type'],
  ['arkts-sendable-definite-assignment', 'Definite assignment assertion is not allowed in "Sendable" classes'],
  ['arkts-sendable-generic-types', 'Type arguments of generic "Sendable" type must be a "Sendable" data type'],
  ['arkts-sendable-imported-variables', 'Only imported variables can be captured by "Sendable" class'],
  ['arkts-sendable-class-decorator', 'Only "@Sendable" decorator can be used on "Sendable" class'],
  [
    'arkts-sendable-obj-init',
    'Objects of "Sendable" type can not be initialized using object literal or array literal',
  ],
  ['arkts-sendable-computed-prop-name', 'Computed property names are not allowed in "Sendable" classes and interfaces'],
  ['arkts-sendable-as-expr', 'Casting "Non-sendable" data to "Sendable" type is not allowed'],
  ['arkts-no-side-effects-imports', 'Importing a module for side-effects only is not supported in shared module'],
  ['arkts-shared-module-exports', 'Only "Sendable" entities can be exported in shared module'],
  ['arkts-shared-module-no-wildcard-export', '"export * from ..." is not allowed in shared module'],
  [
    'arkts-no-ts-import-ets',
    'Only "Sendable" classes and "Sendable" interfaces are allowed for importing from ets into ts file',
  ],
  [
    'arkts-no-ts-sendable-type-inheritance',
    'In ts files, "Sendable" types cannot be used in implements and extends clauses',
  ],
  [
    'arkts-no-dts-sendable-type-export',
    'In sdk ts files, "Sendable" class and "Sendable" interface can not be exported',
  ],
  ['arkts-no-ts-re-export-ets', 'In ts files, entities from ets files can not be re-exported'],
  ['arkts-no-namespace-import-in-ts-import-ets', 'Namespace import is not allowed for importing from ets to ts file'],
  [
    'artkts-no-side-effect-import-in-ts-import-ets',
    'Side effect import is not allowed for importing from ets to ts file',
  ],
  ['arkts-sendable-explicit-field-type', 'Field in sendable class must have type annotation'],
  ['arkts-sendable-function-imported-variables', 'Only imported variables can be captured by "Sendable" function'],
  ['arkts-sendable-function-decorator', 'Only "@Sendable" decorator can be used on "Sendable" function'],
  ['arkts-sendable-typealias-decorator', 'Only "@Sendable" decorator can be used on "Sendable" typeAlias'],
  ['arkts-sendable-typeAlias-declaration', 'Only "FunctionType" can declare "Sendable" typeAlias'],
  [
    'arkts-sendable-function-assignment',
    'Only "Sendable" function or "Sendable" typeAlias object can be assigned to "Sendable" typeAlias',
  ],
  [
    'arkts-sendable-function-overload-decorator',
    'When declaring "@Sendable" overloaded function, needs to add "@Sendable" decorator on each function',
  ],
  ['arkts-sendable-function-property', 'The property of "Sendable" function is limited'],
  ['arkts-sendable-function-as-expr', 'Casting "Non-sendable" function to "Sendable" typeAlias is not allowed'],
  [
    'arkts-sendable-decorator-limited',
    'The "@Sendable" decorator can only be used on "class", "function" and "typeAlias"',
  ],
  [
    'arkts-sendable-beta-compatible',
    'Sendable functions and sendable typealias are not available when compatibleSdkVersionStage is lowering than beta3 of API12',
  ],
  [
    'arkts-taskpool-concurrent-function-args',
    'The function passed to taskpool must be an ordinary function decorated with "@Concurrent"',
  ],
  ['arkts-no-ambiguity-obj-literal', 'The object literal is ambiguity, the type of 1.2 cannot exist'],
])

const ARKTS_LINTER_RULE_LOOKUP = new Map([
  ...ARKTS_LINTER_RULES.map(([name]) => [name.toLowerCase(), name]),
  ['arkts-no-side-effect-import-in-ts-import-ets', 'artkts-no-side-effect-import-in-ts-import-ets'],
])

function formatArktsLinterRulesHelp() {
  return ARKTS_LINTER_RULES.map(([name, description]) => `  ${name.padEnd(48)} ${description}`).join('\n')
}

class JsCliArgumentParser {
  constructor(command, args) {
    this.command = command
    this.args = args
  }

  build() {
    const config = {}
    let hasSign = false
    let hasNoSign = false
    for (let index = 0; index < this.args.length; index += 1) {
      const option = this.args[index]
      if (option === '--help' || option === '-h') continue
      if (/^--(?:logLevel|log-level)=/.test(option)) {
        config.logLevel = option.slice(option.indexOf('=') + 1)
        continue
      }
      if (option === '--silent') {
        config.logLevel = 'silent'
        continue
      }
      if (option === '--clearScreen' || option === '--clear-screen') {
        const value = this.value(++index, option)
        if (!['true', 'false'].includes(value)) this.invalid(option, value, 'true or false')
        config.clearScreen = value === 'true'
        continue
      }
      if (BUILD_VALUE_OPTIONS.has(option)) {
        const key = BUILD_VALUE_OPTIONS.get(option)
        config[key] = this.value(++index, option)
        continue
      }
      if (BUILD_FLAG_OPTIONS.has(option)) {
        config[BUILD_FLAG_OPTIONS.get(option)] = true
        continue
      }
      if (BUILD_APPEND_OPTIONS.has(option)) {
        const key = BUILD_APPEND_OPTIONS.get(option)
        const value = this.value(++index, option)
        config[key] = config[key] === undefined ? value : [config[key]].flat().concat(value)
        continue
      }
      if (option === '--skip-linter') {
        const next = this.args[index + 1]
        if (next === undefined || next.startsWith('-')) {
          config.skipLinter = true
        } else {
          index += 1
          this.appendSkipLinterRules(config, next)
        }
        continue
      }
      if (option.startsWith('--skip-linter=')) {
        this.appendSkipLinterRules(config, option.slice('--skip-linter='.length))
        continue
      }
      if (option === '--no-cache') {
        config.cache = false
        continue
      }
      if (option === '--sign') {
        hasSign = true
        config.signingPolicy = 'require'
        continue
      }
      if (option === '--no-sign') {
        hasNoSign = true
        config.signingPolicy = 'skip'
        continue
      }
      this.unknown(option)
    }
    if (hasSign && hasNoSign) {
      const error = new Error('--sign and --no-sign cannot be used together')
      error.code = 'INVALID_ARKDOWN_CLI_OPTION'
      throw error
    }
    this.oneOf(config, 'analyze', ['normal', 'default', 'verbose', 'false', 'trace'])
    this.oneOf(config, 'logLevel', ['debug', 'info', 'warn', 'error', 'silent'])
    this.oneOf(config, 'action', [
      'assemble',
      'hot-reload-baseline',
      'hot-reload',
      'hot-reload-compile',
      'hot-reload-build',
      'cold-reload',
      'prepare-quickfix',
      'package-quickfix',
      'sign-quickfix',
      'assemble-quickfix',
      'device-test',
    ])
    this.oneOf(config, 'arktsVersion', ['1.1', '1.2'])
    this.oneOf(config, 'coverageMode', ['black', 'white', 'full'])
    if (config.ohosTestCoverage !== undefined) {
      if (!['true', 'false'].includes(config.ohosTestCoverage)) {
        this.invalid('--ohos-test-coverage', config.ohosTestCoverage, 'true or false')
      }
      config.ohosTestCoverage = config.ohosTestCoverage === 'true'
    }
    return config
  }

  check() {
    const config = {}
    this.parseValues(
      config,
      PROJECT_VALUE_OPTIONS,
      new Map([
        ['--crossplatform', 'isCrossplatform'],
        ['--ignore-crossplatform-check', 'ignoreCrossplatformCheck'],
      ]),
    )
    this.oneOf(config, 'target', ['hap', 'hsp', 'har'])
    return config
  }

  clean() {
    const config = {}
    this.parseValues(config, new Map([['--project', 'project']]))
    return config
  }

  parseValues(config, values, flags = new Map()) {
    for (let index = 0; index < this.args.length; index += 1) {
      const option = this.args[index]
      if (option === '--help' || option === '-h') continue
      if (flags.has(option)) {
        config[flags.get(option)] = true
        continue
      }
      const key = values.get(option)
      if (key === undefined) this.unknown(option)
      config[key] = this.value(++index, option)
    }
  }

  value(index, option) {
    const value = this.args[index]
    if (value === undefined || value.length === 0 || value.startsWith('-')) {
      const error = new Error(`${option} requires a value`)
      error.code = 'MISSING_ARKDOWN_CLI_OPTION_VALUE'
      throw error
    }
    return value
  }

  oneOf(config, key, allowed) {
    if (config[key] !== undefined && !allowed.includes(config[key])) {
      this.invalid(key, config[key], allowed.join(', '))
    }
  }

  appendSkipLinterRules(config, rawValue) {
    const parts = rawValue.split(',')
    const rules = []
    for (const part of parts) {
      const trimmed = part.trim()
      if (trimmed.length === 0) {
        this.invalid('--skip-linter', rawValue, 'a built-in ArkTS linter rule name')
      }
      const canonical = ARKTS_LINTER_RULE_LOOKUP.get(trimmed.toLowerCase())
      if (canonical === undefined) {
        this.invalid(
          '--skip-linter',
          trimmed,
          'a built-in ArkTS linter rule name (run `arkdown build --help` for the complete list)',
        )
      }
      rules.push(canonical)
    }
    if (config.skipLinter === true) return
    const existing = Array.isArray(config.skipLinter) ? config.skipLinter : []
    config.skipLinter = [...new Set([...existing, ...rules])]
  }

  invalid(option, value, expected) {
    const error = new Error(`${option} must be ${expected}: ${value}`)
    error.code = 'INVALID_ARKDOWN_CLI_OPTION'
    throw error
  }

  unknown(option) {
    const error = new Error(`unknown ${this.command} option '${option}'`)
    error.code = `UNKNOWN_ARKDOWN_${this.command.toUpperCase()}_OPTION`
    throw error
  }
}

function createPackageRuntime() {
  return require('..')
}

function writeStdout(message, stream = process.stdout) {
  stream.write(`${message}\n`)
}

function writeStderr(message) {
  process.stderr.write(`${new TerminalColors(process.stderr).format('error', message)}\n`)
}

class BuildCliReporter {
  constructor(config, output = {}) {
    this.level = config.logLevel ?? 'info'
    this.signingPolicy = config.signingPolicy
    this.watch = config.watch || config.preview || ['hot-reload-compile', 'hot-reload-build'].includes(config.action)
    this.stdout = output.stdout ?? process.stdout
    this.stderr = output.stderr ?? process.stderr
    this.stdoutColors = new TerminalColors(this.stdout, output.env)
    this.stderrColors = new TerminalColors(this.stderr, output.env)
    this.tty = Boolean(
      this.stdout.isTTY &&
      !(output.env ?? process.env).CI &&
      (output.env ?? process.env).TERM !== 'dumb' &&
      config.clearScreen !== false,
    )
    this.started = performance.now()
    this.artifacts = new Map()
  }

  enabled(level) {
    const levels = { silent: 0, error: 1, warn: 2, info: 3, debug: 4 }
    return levels[this.level] >= levels[level]
  }

  duration(ms) {
    return ms < 1000 ? `${Math.round(ms)}ms` : `${(ms / 1000).toFixed(2)}s`
  }

  clear() {
    if (this.pending) this.stdout.write('\r\x1b[2K')
    this.pending = false
  }

  stopProgress() {
    clearInterval(this.progressTimer)
    this.progressTimer = undefined
    this.activeStage = undefined
    this.clear()
  }

  progressText(fields, complete = false) {
    const completed = complete ? fields.step : fields.step - 1
    const columns = this.stdout.columns > 1 ? this.stdout.columns : 80
    const width = Math.max(4, Math.min(20, columns - 44))
    const filled = Math.floor((completed / fields.total) * width)
    const marker = complete ? '✓' : ['|', '/', '-', '\\'][this.progressFrame % 4]
    const active = !complete && filled < width ? '>' : ''
    const bar = `${'='.repeat(filled)}${active}${'-'.repeat(width - filled - active.length)}`
    const elapsed = complete ? fields.elapsed_ms : performance.now() - this.stageStarted
    const prefix = `${marker} [${bar}] ${completed}/${fields.total} stages | `
    const suffix = ` (${this.duration(elapsed)})`
    const available = columns - 1 - prefix.length - suffix.length
    const label =
      fields.label.length > available ? `${fields.label.slice(0, Math.max(0, available - 1))}…` : fields.label
    return `${prefix}${label}${suffix}`.slice(0, Math.max(0, columns - 1))
  }

  renderProgress() {
    if (!this.activeStage) return
    this.clear()
    this.stdout.write(this.stdoutColors.format('info', this.progressText(this.activeStage)))
    this.pending = true
  }

  startProgress(fields) {
    this.stopProgress()
    this.activeStage = fields
    this.stageStarted = performance.now()
    this.progressFrame = 0
    this.renderProgress()
    this.progressTimer = setInterval(() => {
      this.progressFrame++
      this.renderProgress()
    }, 100)
    this.progressTimer.unref()
  }

  write(level, message) {
    if (!this.enabled(level)) return
    this.clear()
    const stream = ['warn', 'error'].includes(level) ? this.stderr : this.stdout
    const colors = stream === this.stderr ? this.stderrColors : this.stdoutColors
    stream.write(`${level === 'info' ? message : colors.format(level, message)}\n`)
    this.renderProgress()
  }

  log(log) {
    if (!this.enabled(log.level)) return
    const fields = log.fields ?? {}
    if (fields.source === 'rust_stage') {
      const stage = `[${fields.step}/${fields.total}] ${fields.label}`
      if (fields.phase === 'start') {
        if (this.tty) this.startProgress(fields)
        else this.write('info', this.stdoutColors.format('info', `${stage}...`))
      } else if (this.tty) {
        this.stopProgress()
        this.write('info', this.stdoutColors.format('success', this.progressText(fields, true)))
      } else {
        this.write(
          'info',
          `${this.stdoutColors.format('success', '✓')} ${stage} ${this.stdoutColors.format('muted', `(${this.duration(fields.elapsed_ms)})`)}`,
        )
      }
      return
    }
    if (log.message === 'build artifact') {
      if (this.watch && fields.artifact) {
        const previous = this.artifacts.get(fields.artifact)
        const signingStatus =
          fields.signing_status && fields.signing_status !== 'not-applicable'
            ? fields.signing_status
            : previous?.signingStatus
        this.artifacts.set(fields.artifact, {
          path: fields.artifact,
          signingStatus,
        })
      }
      return
    }
    if (log.message === 'watch rebuild started' || log.message === 'watch rebuild failed') {
      this.stopProgress()
      this.artifacts.clear()
    }
    // Watch renders a summary after all artifacts for the completed cycle arrive.
    if (log.message === 'build succeeded' || log.message === 'build succeeded with no output files produced') {
      if (this.watch) {
        const entries = [...this.artifacts.values()]
        const hasStatus = entries.some((entry) => entry.signingStatus)
        this.summary(
          entries.map((entry) => entry.path),
          fields.elapsed_seconds * 1000,
          hasStatus
            ? {
                artifactDetails: entries,
                signed: entries.some((entry) => entry.signingStatus === 'signed'),
                signingPolicy: this.signingPolicy,
              }
            : {},
        )
        this.artifacts.clear()
      }
      return
    }
    const details = Object.entries(fields)
      .filter(([key]) => this.level === 'debug' || ['module', 'plugin', 'code', 'diagnostic', 'error'].includes(key))
      .map(([key, value]) => `${key}=${typeof value === 'string' ? value : JSON.stringify(value)}`)
      .join(' ')
    const prefix = log.level === 'info' ? '[arkdown]' : `[arkdown:${log.level}]`
    this.write(
      log.level,
      `${log.level === 'info' ? this.stdoutColors.format('info', prefix) : prefix} ${log.message}${details ? ` ${details}` : ''}`,
    )
  }

  finish(result) {
    this.summary(result.artifacts ?? [], result.elapsedMs ?? performance.now() - this.started, {
      reloadMode: result.reloadMode,
      artifactDetails: result.artifactDetails,
      signed: result.signed,
      signingPolicy: result.signingPolicy,
    })
  }

  highlight(style, value) {
    return this.stdoutColors.format(style, this.stdoutColors.format('bold', value))
  }

  summary(artifacts, elapsedMs, metadata = {}) {
    this.stopProgress()
    const statusByPath = new Map()
    if (Array.isArray(metadata.artifactDetails)) {
      for (const detail of metadata.artifactDetails) {
        if (!detail?.path) continue
        if (detail.signingStatus === 'signed' || detail.signingStatus === 'unsigned') {
          statusByPath.set(detail.path, detail.signingStatus)
        }
      }
    }
    if (metadata.reloadMode) this.write('info', `Reload mode: ${metadata.reloadMode}`)
    const paths = [...new Set(artifacts)].sort()
    if (paths.length > 0) {
      this.write('info', `\n${this.highlight('info', `Build outputs (${paths.length}):`)}`)
      for (const artifact of paths) {
        const status = statusByPath.get(artifact)
        const suffix = status ? ` ${this.stdoutColors.format('muted', `[${status}]`)}` : ''
        this.write('info', `  ${this.highlight('artifact', artifact)}${suffix}`)
      }
    }
    if (typeof metadata.signed === 'boolean') {
      const signingLabel = metadata.signed
        ? 'signed'
        : metadata.signingPolicy === 'skip'
          ? 'unsigned (skipped via --no-sign)'
          : 'unsigned'
      this.write('info', `Signing: ${this.stdoutColors.format('muted', signingLabel)}`)
    }
    this.write('info', this.highlight('success', `✓ built in ${this.duration(elapsedMs)}`))
    this.clear()
  }

  fail(error) {
    this.stopProgress()
    this.write('error', `✗ Build failed in ${this.duration(performance.now() - this.started)}\nerror: ${error.message}`)
    this.clear()
  }
}

class ArkdownPackageCli {
  constructor(argv, operations, output) {
    this.argv = argv
    this.operations = typeof operations === 'function' ? { build: operations } : (operations ?? {})
    this.output = output
  }

  async run() {
    const [command, ...args] = this.argv
    if (command === 'build') {
      if (args.includes('--help') || args.includes('-h')) {
        this.printBuildHelp()
        return 0
      }
      const config = this.parseBuildArgs(args)
      const reporter = new BuildCliReporter(config, this.output)
      const { clearScreen: _, ...request } = config
      reporter.write(
        'info',
        `${reporter.stdoutColors.format('info', `arkdown v${packageManifest.version}`)} building ${config.mode ?? 'debug'} ${config.target ?? 'hap'}...`,
      )
      try {
        const result = await this.operation('build')({ ...request, onLog: (log) => reporter.log(log) })
        reporter.finish(result)
      } catch (error) {
        reporter.fail(error)
        return 1
      }
      return 0
    }
    if (command === 'check') {
      if (args.includes('--help') || args.includes('-h')) {
        this.printCheckHelp()
        return 0
      }
      await this.operation('check')(this.parseCheckArgs(args))
      return 0
    }
    if (command === 'clean') {
      if (args.includes('--help') || args.includes('-h')) {
        this.printCleanHelp()
        return 0
      }
      await this.operation('clean')(this.parseCleanArgs(args))
      return 0
    }
    if (this.argv.includes('--help') || this.argv.includes('-h') || command === undefined) {
      this.printHelp()
      return 0
    }
    if (this.argv.includes('--version') || this.argv.includes('-v') || command === 'version') {
      writeStdout(packageManifest.version)
      return 0
    }
    const error = new Error(`Unknown arkdown command "${command}". Supported commands: build, check, clean.`)
    error.code = 'ARKDOWN_CLI_COMMAND_UNSUPPORTED'
    throw error
  }

  parseBuildArgs(args) {
    return new JsCliArgumentParser('build', args).build()
  }

  parseCheckArgs(args) {
    return new JsCliArgumentParser('check', args).check()
  }

  parseCleanArgs(args) {
    return new JsCliArgumentParser('clean', args).clean()
  }

  operation(name) {
    return this.operations[name] || createPackageRuntime()[name]
  }

  printHelp() {
    writeStdout(`Usage: arkdown <command> [options]

Options:
  -v, --version      Show the arkdown package version.
  -h, --help         Display help.

Commands:
  build              Build an OpenHarmony artifact.
  check              Check ArkTS sources without building.
  clean              Remove generated project and module outputs.
  version            Show the arkdown package version.

Examples:
  arkdown build --project . --target hap
  arkdown build --project . --arkts-version 1.2
  arkdown check --project .
  arkdown clean --project .`)
  }

  printBuildHelp() {
    writeStdout(
      `arkdown build

Options:
  --project <dir>     Project root. Defaults to current directory.
  --target <kind>     Output artifact: hap, hsp, har, app, or test. Defaults to hap.
  --mode <mode>       Build mode: debug, release, test, or any custom mode
                      declared in app.buildModeSet. Defaults to debug.
  --action <action>   Build action. Defaults to assemble.
                      hot-reload-baseline and hot-reload run once using patchConfig.
                      hot-reload-compile and hot-reload-build start a watcher.
                      Also supports cold-reload, QuickFix, and device-test actions.
  --analyze <mode>    Hook metrics: normal, verbose, false, or trace.
  -l, --logLevel <level>
                      Console logging: debug, info (default), warn, error, silent.
                      Also accepts --log-level. Silent keeps failure exit codes.
  --clearScreen <boolean>
                      Update progress in place on a terminal (default true).
                      Use false for persistent progress lines. No animation in CI.
  --silent            Suppress all build output.
  --module, -m <name> Scope build to one module.
  --product <name>    Product name from build-profile.json5.
  --build-target-name <name>
                      Named build-profile target.
  --build-version <value>
                      Override buildVersion for this invocation.
  --arkts-version <version>
                      Override the selected product's arkTSVersion with 1.1 or
                      1.2. Products without arkTSVersion default to 1.1.
  --watch             Rebuild on changes.
  --preview           Preview resource rebuild mode.
  --check-entry       Require exactly one @Entry on the previewed page.
  --debug-line        Emit ArkUI Inspector debugLine source locations on system components.
  --coverage          Instrument generated JavaScript for coverage.
  --ohos-debug-asan   Enable AddressSanitizer for the generated package.
  --ohos-enable-hwasan
                      Enable HWAddressSanitizer for the generated package.
  --enable-zig        Compile native C/C++ with zig cc and zig c++.
  --disable-abc-cache Disable CompileArkTS cache.
  --crossplatform     Enable ArkUI-X cross-platform API validation.
  --ignore-crossplatform-check
                      Downgrade cross-platform API errors to warnings.
  --skip-checker      Skip ArkTS linter and TypeScript build diagnostics while
                      retaining type facts required for correct transforms.
  --skip-linter [rule,...]
                      Disable built-in ArkTS linter checks during build while
                      keeping TypeScript diagnostics and transform type facts.
                      Without a value, disables all built-in linter rules.
                      Pass a rule name or comma-separated list (repeatable)
                      to disable only specific rules.
  --cache-file <path> Override es2abc cache file.
  --hvigor-plugin-file <path>
                      Load a compatible TS/JS compile-plugin module.
  --compile-plugin-path <path>
                      Load a TS/JS compile-plugin module. May be repeated.
  --sign              Require package signing for this build and fail if signing
                      configuration or materials are missing. Mutually exclusive
                      with --no-sign.
  --no-sign           Skip all signing tasks without reading signing materials,
                      removing stale signed outputs and emitting unsigned
                      packages. Mutually exclusive with --sign.
  --no-cache          Disable coarse build cache and ABC cache.

Built-in ArkTS Linter Rules (${ARKTS_LINTER_RULES.length}):
${formatArktsLinterRulesHelp()}`,
      this.output?.stdout,
    )
  }

  printCheckHelp() {
    writeStdout(
      `arkdown check

Options:
  --project <dir>     Project root. Defaults to current directory.
  --target <kind>     Check context: hap, hsp, or har. Defaults to hap.
  --module, -m <name> Scope checking to one module.
  --product <name>    Product name from build-profile.json5.
  --build-target-name <name>
                      Named build-profile target.
  --mode <mode>       Use debug (default), release, test, or a custom mode
                      declared in app.buildModeSet.
  --crossplatform     Enable ArkUI-X cross-platform API validation.
  --ignore-crossplatform-check
                      Downgrade cross-platform API errors to warnings.`,
      this.output?.stdout,
    )
  }

  printCleanHelp() {
    writeStdout(`arkdown clean

Options:
  --project <dir>     Project root. Defaults to current directory.`)
  }
}

if (
  require.main === module &&
  ['build', 'check'].includes(process.argv[2]) &&
  typeof global.gc !== 'function' &&
  !process.execArgv.includes('--no-expose-gc')
) {
  // Current Hvigor calcChildExecArgv exposes GC by default; serviceChecker
  // uses it after releasing compiler state. Process ownership stays in JS.
  const { spawnSync } = require('node:child_process')
  const child = spawnSync(
    process.execPath,
    [...process.execArgv, '--expose-gc', __filename, ...process.argv.slice(2)],
    { stdio: 'inherit' },
  )
  if (child.error) writeStderr(`error: ${child.error.message}`)
  process.exitCode = child.status ?? 1
} else if (require.main === module) {
  new ArkdownPackageCli(process.argv.slice(2))
    .run()
    .then((code) => {
      process.exitCode = code
    })
    .catch((error) => {
      writeStderr(`error: ${error.message}`)
      process.exitCode = 1
    })
}

module.exports = {
  ARKTS_LINTER_RULES,
  ArkdownPackageCli,
}
