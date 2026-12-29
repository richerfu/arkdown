'use strict'

const crypto = require('node:crypto')
const fs = require('node:fs')
const Module = require('node:module')
const path = require('node:path')
const v8 = require('node:v8')

const inputPath = process.argv[2]
const outputPath = process.argv[3]
const resumePath = process.argv[4]

const origReadFileSync = fs.readFileSync.bind(fs)
const origReadFile = fs.readFile.bind(fs)
const origPromisesReadFile =
  fs.promises && typeof fs.promises.readFile === 'function'
    ? fs.promises.readFile.bind(fs.promises)
    : null
const origWriteFileSync = fs.writeFileSync.bind(fs)
const origStderrWrite = process.stderr.write.bind(process.stderr)
const origLoad = Module._load
const origResolveFilename = Module._resolveFilename

const input = JSON.parse(origReadFileSync(inputPath, 'utf8'))

const logs = []
const trackedFiles = new Set()
const envReads = Object.create(null)
let trackingActive = false

function pushLog(level, tag, message) {
  logs.push({ level, tag: String(tag || 'hvigor'), message: String(message ?? '') })
}

function diagnosticError(code, message) {
  const err = new Error(`${code}: ${message}`)
  err.code = code
  err.arkdownDiagnostic = true
  return err
}

function cloneDeep(value) {
  if (value === undefined || value === null) return value
  if (typeof value !== 'object') return value
  try {
    return v8.deserialize(v8.serialize(value))
  } catch {
    return JSON.parse(JSON.stringify(value))
  }
}

function freezeDeep(value) {
  if (!value || typeof value !== 'object') return value
  Object.freeze(value)
  for (const key of Object.keys(value)) {
    freezeDeep(value[key])
  }
  return value
}

function normalizePathKey(p) {
  return path.normalize(path.resolve(p))
}

function stripLastExtension(filePath) {
  const resolved = path.resolve(filePath)
  const sepIdx = Math.max(resolved.lastIndexOf('/'), resolved.lastIndexOf('\\'))
  const dotIdx = resolved.lastIndexOf('.')
  if (dotIdx > sepIdx) {
    return resolved.slice(0, dotIdx)
  }
  return resolved
}

function recordTrackedFile(filePath) {
  if (!trackingActive || typeof filePath !== 'string' || !filePath) return
  try {
    const resolved = path.resolve(filePath)
    if (fs.existsSync(resolved) && fs.statSync(resolved).isFile()) {
      trackedFiles.add(resolved)
    }
  } catch {
    // ignore invalid/unreadable paths
  }
}

function isPlainObject(value) {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value)
}

function waitForResumeLine() {
  return new Promise((resolve, reject) => {
    let buffer = ''
    const cleanup = () => {
      process.stdin.removeListener('data', onData)
      process.stdin.removeListener('end', onEnd)
      process.stdin.removeListener('error', onError)
      process.stdin.pause()
      if (typeof process.stdin.unref === 'function') {
        process.stdin.unref()
      }
    }
    const onData = (chunk) => {
      buffer += chunk.toString('utf8')
      if (buffer.includes('\n')) {
        cleanup()
        resolve()
      }
    }
    const onEnd = () => {
      cleanup()
      resolve()
    }
    const onError = (err) => {
      cleanup()
      reject(err)
    }
    process.stdin.on('data', onData)
    process.stdin.once('end', onEnd)
    process.stdin.once('error', onError)
    process.stdin.resume()
  })
}

// ---------------------------------------------------------------------------
// Pure JS JSON5 parser (no external npm dependencies required)
// ---------------------------------------------------------------------------
function parseJson5(text, sourceFile) {
  let pos = 0
  const len = text.length

  function syntaxErr(msg) {
    return diagnosticError(
      'JSON_READER_SYNTAX_ERROR',
      `${msg} in ${sourceFile || '<json5>'} at offset ${pos}`,
    )
  }

  function skipWsAndComments() {
    while (pos < len) {
      const ch = text.charCodeAt(pos)
      if (
        ch === 0x20 ||
        ch === 0x09 ||
        ch === 0x0a ||
        ch === 0x0d ||
        ch === 0x0b ||
        ch === 0x0c ||
        ch === 0xa0 ||
        ch === 0xfeff
      ) {
        pos++
        continue
      }
      if (ch === 0x2f && pos + 1 < len) {
        const next = text.charCodeAt(pos + 1)
        if (next === 0x2f) {
          pos += 2
          while (pos < len && text.charCodeAt(pos) !== 0x0a && text.charCodeAt(pos) !== 0x0d) pos++
          continue
        }
        if (next === 0x2a) {
          pos += 2
          let closed = false
          while (pos + 1 < len) {
            if (text.charCodeAt(pos) === 0x2a && text.charCodeAt(pos + 1) === 0x2f) {
              pos += 2
              closed = true
              break
            }
            pos++
          }
          if (!closed) throw syntaxErr('Unterminated block comment')
          continue
        }
      }
      break
    }
  }

  function parseString(quote) {
    pos++
    let out = ''
    while (pos < len) {
      const ch = text[pos++]
      if (ch === quote) return out
      if (ch === '\\') {
        if (pos >= len) throw syntaxErr('Unterminated escape sequence')
        const esc = text[pos++]
        switch (esc) {
          case '\n':
            break
          case '\r':
            if (text[pos] === '\n') pos++
            break
          case 'b':
            out += '\b'
            break
          case 'f':
            out += '\f'
            break
          case 'n':
            out += '\n'
            break
          case 'r':
            out += '\r'
            break
          case 't':
            out += '\t'
            break
          case 'v':
            out += '\v'
            break
          case '0':
            out += '\0'
            break
          case 'x': {
            const hex = text.slice(pos, pos + 2)
            if (!/^[0-9a-fA-F]{2}$/.test(hex)) throw syntaxErr('Invalid hex escape')
            pos += 2
            out += String.fromCharCode(parseInt(hex, 16))
            break
          }
          case 'u': {
            const hex = text.slice(pos, pos + 4)
            if (!/^[0-9a-fA-F]{4}$/.test(hex)) throw syntaxErr('Invalid unicode escape')
            pos += 4
            out += String.fromCharCode(parseInt(hex, 16))
            break
          }
          default:
            out += esc
            break
        }
      } else {
        out += ch
      }
    }
    throw syntaxErr('Unterminated string literal')
  }

  function parseIdentKey() {
    const start = pos
    while (pos < len) {
      const ch = text[pos]
      if (/[a-zA-Z0-9_$]/.test(ch) || ch.charCodeAt(0) > 127) {
        pos++
      } else {
        break
      }
    }
    if (pos === start) throw syntaxErr('Expected property name')
    return text.slice(start, pos)
  }

  function parseNumber() {
    const start = pos
    if (text[pos] === '+' || text[pos] === '-') pos++
    if (text.startsWith('Infinity', pos)) {
      pos += 8
      return text[start] === '-' ? -Infinity : Infinity
    }
    if (text.startsWith('NaN', pos)) {
      pos += 3
      return NaN
    }
    if (text[pos] === '0' && (text[pos + 1] === 'x' || text[pos + 1] === 'X')) {
      pos += 2
      const hexStart = pos
      while (pos < len && /[0-9a-fA-F]/.test(text[pos])) pos++
      if (pos === hexStart) throw syntaxErr('Invalid hexadecimal number')
      const n = parseInt(text.slice(hexStart, pos), 16)
      return text[start] === '-' ? -n : n
    }
    while (pos < len && /[0-9]/.test(text[pos])) pos++
    if (text[pos] === '.') {
      pos++
      while (pos < len && /[0-9]/.test(text[pos])) pos++
    }
    if (text[pos] === 'e' || text[pos] === 'E') {
      pos++
      if (text[pos] === '+' || text[pos] === '-') pos++
      while (pos < len && /[0-9]/.test(text[pos])) pos++
    }
    const raw = text.slice(start, pos)
    const num = Number(raw)
    if (Number.isNaN(num)) throw syntaxErr(`Invalid number "${raw}"`)
    return num
  }

  function parseValue() {
    skipWsAndComments()
    if (pos >= len) throw syntaxErr('Unexpected end of JSON5 input')
    const ch = text[pos]
    if (ch === '{') return parseObject()
    if (ch === '[') return parseArray()
    if (ch === '"' || ch === "'") return parseString(ch)
    if (ch === 't' && text.startsWith('true', pos)) {
      pos += 4
      return true
    }
    if (ch === 'f' && text.startsWith('false', pos)) {
      pos += 5
      return false
    }
    if (ch === 'n' && text.startsWith('null', pos)) {
      pos += 4
      return null
    }
    if (ch === '+' || ch === '-' || ch === '.' || (ch >= '0' && ch <= '9') || ch === 'I' || ch === 'N') {
      return parseNumber()
    }
    throw syntaxErr(`Unexpected token "${ch}"`)
  }

  function parseObject() {
    pos++
    const obj = {}
    skipWsAndComments()
    if (text[pos] === '}') {
      pos++
      return obj
    }
    while (pos < len) {
      skipWsAndComments()
      if (text[pos] === '}') {
        pos++
        return obj
      }
      let key
      if (text[pos] === '"' || text[pos] === "'") {
        key = parseString(text[pos])
      } else {
        key = parseIdentKey()
      }
      skipWsAndComments()
      if (text[pos] !== ':') throw syntaxErr('Expected ":" after property name')
      pos++
      obj[key] = parseValue()
      skipWsAndComments()
      if (text[pos] === ',') {
        pos++
        continue
      }
      if (text[pos] === '}') {
        pos++
        return obj
      }
      throw syntaxErr('Expected "," or "}" in object')
    }
    throw syntaxErr('Unterminated object')
  }

  function parseArray() {
    pos++
    const arr = []
    skipWsAndComments()
    if (text[pos] === ']') {
      pos++
      return arr
    }
    while (pos < len) {
      skipWsAndComments()
      if (text[pos] === ']') {
        pos++
        return arr
      }
      arr.push(parseValue())
      skipWsAndComments()
      if (text[pos] === ',') {
        pos++
        continue
      }
      if (text[pos] === ']') {
        pos++
        return arr
      }
      throw syntaxErr('Expected "," or "]" in array')
    }
    throw syntaxErr('Unterminated array')
  }

  const value = parseValue()
  skipWsAndComments()
  if (pos !== len) throw syntaxErr('Unexpected trailing characters')
  return value
}

// ---------------------------------------------------------------------------
// process.env Proxy & fs.readFileSync tracking
// ---------------------------------------------------------------------------
const rawEnv = process.env
const initialEnvSnapshot = Object.create(null)
for (const key of Object.keys(rawEnv)) {
  initialEnvSnapshot[key] = rawEnv[key] === undefined ? null : String(rawEnv[key])
}
const OBJECT_PROTO_KEYS = new Set(Object.getOwnPropertyNames(Object.prototype))

function recordEnvRead(prop) {
  if (!trackingActive || typeof prop !== 'string' || OBJECT_PROTO_KEYS.has(prop)) return
  if (!(prop in envReads)) {
    envReads[prop] = Object.prototype.hasOwnProperty.call(initialEnvSnapshot, prop)
      ? initialEnvSnapshot[prop]
      : null
  }
}

const envProxy = new Proxy(rawEnv, {
  get(target, prop, receiver) {
    recordEnvRead(prop)
    return Reflect.get(target, prop, receiver)
  },
  has(target, prop) {
    recordEnvRead(prop)
    return Reflect.has(target, prop)
  },
  getOwnPropertyDescriptor(target, prop) {
    recordEnvRead(prop)
    return Reflect.getOwnPropertyDescriptor(target, prop)
  },
  ownKeys(target) {
    const keys = Reflect.ownKeys(target)
    for (const k of keys) {
      if (typeof k === 'string') recordEnvRead(k)
    }
    return keys
  },
  set(target, prop, value) {
    target[prop] = value === undefined ? 'undefined' : String(value)
    return true
  },
  deleteProperty(target, prop) {
    return Reflect.deleteProperty(target, prop)
  },
})

Object.defineProperty(process, 'env', {
  value: envProxy,
  configurable: true,
  writable: true,
  enumerable: true,
})

function recordTrackedPathArg(filePath) {
  if (typeof filePath === 'string') {
    recordTrackedFile(filePath)
  } else if (filePath instanceof URL) {
    try {
      recordTrackedFile(require('node:url').fileURLToPath(filePath))
    } catch {
      // ignore non-file URLs
    }
  } else if (Buffer.isBuffer(filePath)) {
    recordTrackedFile(filePath.toString('utf8'))
  }
}

fs.readFileSync = function patchedReadFileSync(filePath, options) {
  recordTrackedPathArg(filePath)
  return origReadFileSync(filePath, options)
}

fs.readFile = function patchedReadFile(filePath, ...rest) {
  recordTrackedPathArg(filePath)
  return origReadFile(filePath, ...rest)
}

if (origPromisesReadFile) {
  fs.promises.readFile = function patchedPromisesReadFile(filePath, ...rest) {
    recordTrackedPathArg(filePath)
    return origPromisesReadFile(filePath, ...rest)
  }
}

// ---------------------------------------------------------------------------
// State containers
// ---------------------------------------------------------------------------
const projectRoot = input.projectRoot
const projectName = input.projectName
let projectBuildProfile = cloneDeep(input.projectBuildProfile)
const originalProjectBuildProfile = cloneDeep(input.projectBuildProfile)
let appJson = cloneDeep(input.appJson)
let rootPackageJson = input.rootPackageJson ? cloneDeep(input.rootPackageJson) : null
let projectOverrides = { signingConfig: null, appOpt: null }

const extParams = cloneDeep(input.extParams || {})
const properties = cloneDeep(input.properties || {})
const explicitProperties = cloneDeep(input.explicitProperties || {})
const startParams = cloneDeep(input.startParams || {})
const commandEntryTasks = Array.isArray(input.commandEntryTasks) ? input.commandEntryTasks.slice() : []
const extraConfigMap = new Map(Object.entries(extParams))

// Strictly root-keyed preloaded module map so replacing a module name with a
// different srcPath (`excludeNodeByName` + `includeNode`) never reads stale data.
const preloadedModulesByRoot = new Map()
for (const mod of input.modules || []) {
  preloadedModulesByRoot.set(normalizePathKey(mod.root), mod)
}

const moduleStates = new Map()
const compilePlugins = []
let expectedModulesSnapshot = null

function checkModulesUnchanged(expected, candidateModules) {
  if (!expected) return
  if (!Array.isArray(candidateModules)) {
    throw diagnosticError(
      'ARKDOWN_HVIGOR_DYNAMIC_MODULE_MUTATION_UNSUPPORTED',
      'Mutating project build-profile modules via appContext.setBuildProfileOpt is not supported after nodesInitialized; use hvigorConfig.includeNode / hvigorConfig.excludeNodeByName in hvigorconfig.ts instead.',
    )
  }
  const expectedByName = new Map()
  for (const item of expected) {
    expectedByName.set(item.name, normalizePathKey(path.resolve(projectRoot, item.srcPath)))
  }
  const seen = new Set()
  for (const mod of candidateModules) {
    if (!mod || typeof mod.name !== 'string' || typeof mod.srcPath !== 'string') {
      throw diagnosticError(
        'ARKDOWN_HVIGOR_DYNAMIC_MODULE_MUTATION_UNSUPPORTED',
        'Invalid module entry in appContext.setBuildProfileOpt; use hvigorConfig.includeNode / hvigorConfig.excludeNodeByName in hvigorconfig.ts to manage modules.',
      )
    }
    if (!expectedByName.has(mod.name) || seen.has(mod.name)) {
      throw diagnosticError(
        'ARKDOWN_HVIGOR_DYNAMIC_MODULE_MUTATION_UNSUPPORTED',
        `Adding or duplicating module '${mod.name}' via appContext.setBuildProfileOpt is not supported after nodesInitialized; use hvigorConfig.includeNode in hvigorconfig.ts instead.`,
      )
    }
    const resolvedSrc = normalizePathKey(path.resolve(projectRoot, mod.srcPath))
    if (resolvedSrc !== expectedByName.get(mod.name)) {
      throw diagnosticError(
        'ARKDOWN_HVIGOR_DYNAMIC_MODULE_MUTATION_UNSUPPORTED',
        `Changing srcPath of module '${mod.name}' via appContext.setBuildProfileOpt is not supported after nodesInitialized; use hvigorConfig.excludeNodeByName and hvigorConfig.includeNode in hvigorconfig.ts instead.`,
      )
    }
    seen.add(mod.name)
  }
  if (seen.size !== expectedByName.size) {
    throw diagnosticError(
      'ARKDOWN_HVIGOR_DYNAMIC_MODULE_MUTATION_UNSUPPORTED',
      'Removing modules via appContext.setBuildProfileOpt is not supported after nodesInitialized; use hvigorConfig.excludeNodeByName in hvigorconfig.ts instead.',
    )
  }
}

// ---------------------------------------------------------------------------
// Upstream validation & buildOption deep-merge helpers
// ---------------------------------------------------------------------------
function checkBuildProfile(oldBp, newBp) {
  const oldProducts = oldBp && oldBp.app && Array.isArray(oldBp.app.products) ? oldBp.app.products : null
  const newProducts = newBp && newBp.app && Array.isArray(newBp.app.products) ? newBp.app.products : null
  if (!oldProducts || !newProducts || oldProducts.length !== newProducts.length) {
    throw diagnosticError(
      'CAN_NOT_ADD_OR_DELETE_PRODUCTS',
      'Cannot add or delete products in build-profile.json5.',
    )
  }
  for (const oldProd of oldProducts) {
    const found = newProducts.find((p) => p && p.name === oldProd.name)
    if (!found) {
      throw diagnosticError(
        'CAN_NOT_CHANGE_NAME_OR_RUNTIME_PRODUCTS',
        `Cannot change product name '${oldProd.name}' in build-profile.json5.`,
      )
    }
    if (found.runtimeOS !== oldProd.runtimeOS) {
      throw diagnosticError(
        'CAN_NOT_CHANGE_NAME_OR_RUNTIME_PRODUCTS',
        `Cannot change product '${oldProd.name}' runtimeOS from '${oldProd.runtimeOS}' to '${found.runtimeOS}'.`,
      )
    }
  }
  for (const list of [newProducts, (newBp && newBp.app && newBp.app.buildModeSet) || []]) {
    for (const item of list) {
      if (item?.buildOption?.arkOptions?.tscConfig?.maxFlowDepth !== undefined) {
        pushLog(
          'warn',
          'ProjectBuildProfileLoader',
          'Setting maxFlowDepth in hvigorfile.ts is not supported and may cause side effects.',
        )
        break
      }
    }
  }
}

function validateDependencyObject(deps) {
  if (!deps || typeof deps !== 'object' || Array.isArray(deps)) return
  for (const key of Object.keys(deps)) {
    if (typeof deps[key] !== 'string') {
      throw diagnosticError(
        'DEPENDENCY_VERSION_IS_NOT_A_STRING',
        `Dependency '${key}' version must be a string, got ${typeof deps[key]}`,
      )
    }
  }
}

function deepMergeBuildOption(lower, higher, keyPath = '') {
  if (higher === undefined || (keyPath === '' && higher === null)) return cloneDeep(lower)
  if (lower === undefined) return cloneDeep(higher)
  if (isPlainObject(lower) && isPlainObject(higher)) {
    const merged = cloneDeep(lower)
    for (const key of Object.keys(higher)) {
      if (!Object.prototype.hasOwnProperty.call(higher, key)) continue
      const nextPath = keyPath ? `${keyPath}.${key}` : key
      if (Object.prototype.hasOwnProperty.call(merged, key)) {
        merged[key] = deepMergeBuildOption(merged[key], higher[key], nextPath)
      } else {
        merged[key] = cloneDeep(higher[key])
      }
    }
    return merged
  }
  if (
    Array.isArray(lower) &&
    Array.isArray(higher) &&
    keyPath === 'resOptions.compression.filters'
  ) {
    return [...cloneDeep(higher), ...cloneDeep(lower)]
  }
  return cloneDeep(higher)
}

function buildModePreset(buildModeName) {
  if (buildModeName === 'debug' || buildModeName === 'test') {
    return { debuggable: true }
  }
  if (buildModeName === 'release') {
    return { debuggable: false }
  }
  return {}
}

function moduleOptionPreset(optionName) {
  if (optionName === 'default' || optionName === 'debug') {
    return { debuggable: true }
  }
  if (optionName === 'release') {
    return { debuggable: false }
  }
  return {}
}

function resolveMappedBuildOptionName(modProfile, buildModeName, targetName) {
  const binders = modProfile && Array.isArray(modProfile.buildModeBinder) ? modProfile.buildModeBinder : []
  for (let i = binders.length - 1; i >= 0; i--) {
    const binder = binders[i]
    if (!binder || binder.buildModeName !== buildModeName || !Array.isArray(binder.mappings)) {
      continue
    }
    for (let j = binder.mappings.length - 1; j >= 0; j--) {
      const mapping = binder.mappings[j]
      if (mapping && mapping.targetName === targetName && mapping.buildOptionName) {
        return mapping.buildOptionName
      }
    }
  }
  if (targetName === 'ohosTest') return 'default'
  return buildModeName
}

function resolveBuildOptionSetEntry(modProfile, optionName, stack = []) {
  const set = modProfile && Array.isArray(modProfile.buildOptionSet) ? modProfile.buildOptionSet : []
  let entry = null
  for (let i = set.length - 1; i >= 0; i--) {
    if (set[i] && set[i].name === optionName) {
      entry = set[i]
      break
    }
  }
  if (!entry) return undefined
  if (stack.includes(optionName)) {
    return cloneDeep(entry)
  }
  let base = {}
  if (typeof entry.copyFrom === 'string' && entry.copyFrom) {
    const parent = resolveBuildOptionSetEntry(modProfile, entry.copyFrom, [...stack, optionName])
    if (parent) base = parent
  }
  const own = cloneDeep(entry)
  delete own.copyFrom
  return deepMergeBuildOption(base, own)
}

function resolveProjectBuildModeOption(buildModeName) {
  const modes =
    projectBuildProfile && projectBuildProfile.app && Array.isArray(projectBuildProfile.app.buildModeSet)
      ? projectBuildProfile.app.buildModeSet
      : []
  for (let i = modes.length - 1; i >= 0; i--) {
    if (modes[i] && modes[i].name === buildModeName) {
      return modes[i].buildOption
    }
  }
  return undefined
}

function resolveModuleTargetBuildOption(modState, targetName, projectTarget) {
  const modTargets =
    modState.buildProfile && Array.isArray(modState.buildProfile.targets)
      ? modState.buildProfile.targets
      : []
  for (let i = modTargets.length - 1; i >= 0; i--) {
    const entry = modTargets[i]
    if (entry && entry.name === targetName) {
      return (entry.config && entry.config.buildOption) || entry.buildOption
    }
  }
  return projectTarget && projectTarget.config && projectTarget.config.buildOption
}

function resolveEffectiveTargetBuildOption(modState, targetName, projectTarget) {
  const buildModeName = input.buildMode
  const optionName = resolveMappedBuildOptionName(modState.buildProfile, buildModeName, targetName)
  const currentProduct = resolveCurrentProductOpt()

  let merged = {}
  merged = deepMergeBuildOption(merged, buildModePreset(buildModeName))
  merged = deepMergeBuildOption(merged, moduleOptionPreset(optionName))
  merged = deepMergeBuildOption(merged, resolveProjectBuildModeOption(buildModeName))
  merged = deepMergeBuildOption(merged, currentProduct && currentProduct.buildOption)
  merged = deepMergeBuildOption(merged, modState.buildProfile && modState.buildProfile.buildOption)
  merged = deepMergeBuildOption(
    merged,
    resolveBuildOptionSetEntry(modState.buildProfile, optionName),
  )
  merged = deepMergeBuildOption(
    merged,
    resolveModuleTargetBuildOption(modState, targetName, projectTarget),
  )
  merged = deepMergeBuildOption(merged, modState.buildOptionOverride)
  return merged
}

// ---------------------------------------------------------------------------
// NormalizedFile, FileUtil, PathUtil, Json5Reader, HvigorLogger
// ---------------------------------------------------------------------------
class NormalizedFile {
  constructor(filePath) {
    this.filePath = filePath
    Object.freeze(this)
  }

  getPath() {
    return this.filePath
  }

  toString() {
    return this.filePath
  }

  file(rel) {
    const resolved = path.resolve(this.filePath, rel)
    if (!fs.existsSync(resolved)) {
      throw diagnosticError('FAILED_OPERATE_FILE', `the path: ${resolved} does not exist`)
    }
    return new NormalizedFile(resolved)
  }

  asFileList() {
    if (!fs.existsSync(this.filePath) || !fs.statSync(this.filePath).isDirectory()) {
      return [this]
    }
    const list = [this]
    const walk = (dir) => {
      for (const entry of fs.readdirSync(dir).sort()) {
        const full = path.join(dir, entry)
        list.push(new NormalizedFile(full))
        if (fs.statSync(full).isDirectory()) walk(full)
      }
    }
    walk(this.filePath)
    return list
  }
}

class Json5Reader {
  static getJson5Obj(filePath, encoding = 'utf-8') {
    const resolved = path.resolve(String(filePath))
    if (!fs.existsSync(resolved)) {
      throw diagnosticError('FILE_NOT_EXIST', `File does not exist: ${resolved}`)
    }
    recordTrackedFile(resolved)
    const content = origReadFileSync(resolved, { encoding })
    return parseJson5(content, resolved)
  }

  static async readJson5File(filePath, encoding = 'utf-8') {
    return Json5Reader.getJson5Obj(filePath, encoding)
  }

  static getJson5ObjProp(obj, propPath) {
    let cur = obj
    for (const part of String(propPath).split('.')) {
      if (cur == null || cur[part] === undefined) return undefined
      cur = cur[part]
    }
    return cur
  }
}

function resolveFileArg(target) {
  return typeof target === 'string' ? target : target && target.filePath
}

class FileUtil {
  static exist(target) {
    if (typeof target !== 'string') {
      throw diagnosticError(
        'FAILED_OPERATE_FILE',
        'The parameter type is invalid. The function requires the string type.',
      )
    }
    return fs.existsSync(target)
  }

  static isDictionary(target) {
    const p = resolveFileArg(target)
    if (!fs.existsSync(p)) {
      throw diagnosticError('FAILED_OPERATE_FILE', `the Path: ${p} does not exist`)
    }
    return fs.statSync(p).isDirectory()
  }

  static isFile(target) {
    const p = resolveFileArg(target)
    if (!fs.existsSync(p)) {
      throw diagnosticError('FAILED_OPERATE_FILE', `the Path: ${p} does not exist`)
    }
    return fs.statSync(p).isFile()
  }

  static ensureDirSync(target) {
    if (!fs.existsSync(target)) {
      fs.mkdirSync(target, { recursive: true })
    }
  }

  static ensureFileSync(target) {
    if (!fs.existsSync(target)) {
      fs.mkdirSync(path.dirname(target), { recursive: true })
      origWriteFileSync(target, '')
    }
  }

  static readFileSync(target) {
    const p = resolveFileArg(target)
    if (!FileUtil.isFile(p)) throw diagnosticError('IS_NOT_A_FILE_PATH', `Not a file path: ${p}`)
    recordTrackedFile(p)
    return origReadFileSync(p)
  }

  static async readFile(target) {
    return FileUtil.readFileSync(target)
  }

  static readJson5(target) {
    const p = resolveFileArg(target)
    if (!FileUtil.isFile(p)) throw diagnosticError('IS_NOT_A_FILE_PATH', `Not a file path: ${p}`)
    return Json5Reader.getJson5Obj(p)
  }

  static writeFileSync(target, content) {
    const p = resolveFileArg(target)
    if (!FileUtil.isFile(p)) throw diagnosticError('IS_NOT_A_FILE_PATH', `Not a file path: ${p}`)
    origWriteFileSync(p, content, 'utf-8')
  }

  static async writeFile(target, content) {
    FileUtil.writeFileSync(target, content)
  }

  static copyFileSync(src, dest) {
    const p = resolveFileArg(src)
    if (!FileUtil.isFile(p)) throw diagnosticError('IS_NOT_A_FILE_PATH', `Not a file path: ${p}`)
    recordTrackedFile(p)
    fs.copyFileSync(p, dest)
  }

  static async copyFile(src, dest) {
    FileUtil.copyFileSync(src, dest)
  }

  static pathResolve(...parts) {
    return path.resolve(...parts)
  }
}

class PathUtil {
  static getHvigorCacheDir() {
    return input.hvigorCacheDir || path.join(projectRoot, '.hvigor')
  }

  static getReportDirPath() {
    return path.resolve(PathUtil.getHvigorCacheDir(), 'report')
  }

  static checkCopyPathIsSame(a, b) {
    try {
      const sa = fs.statSync(a)
      const sb = fs.statSync(b)
      return Boolean(sa.ino && sa.dev && sa.ino === sb.ino && sa.dev === sb.dev)
    } catch {
      return false
    }
  }
}

class HvigorLogger {
  static getLogger(name) {
    const tag = String(name || 'hvigor')
    return {
      debug: (...args) => pushLog('debug', tag, args.join(' ')),
      info: (...args) => pushLog('info', tag, args.join(' ')),
      warn: (...args) => pushLog('warn', tag, args.join(' ')),
      error: (...args) => pushLog('error', tag, args.join(' ')),
      printErrorExit(code, params) {
        const suffix = Array.isArray(params) && params.length ? ` (${params.join(', ')})` : ''
        throw diagnosticError(String(code), `${code}${suffix}`)
      },
      printErrorExitWithoutStack(code, params) {
        const suffix = Array.isArray(params) && params.length ? ` (${params.join(', ')})` : ''
        throw diagnosticError(String(code), `${code}${suffix}`)
      },
      errorMessageExit(nameOrCode, message) {
        throw diagnosticError(String(nameOrCode || 'HVIGOR_ERROR'), String(message || nameOrCode))
      },
    }
  }
}

// ---------------------------------------------------------------------------
// CoreConfig (returned by node.getConfigOpt())
// ---------------------------------------------------------------------------
class CoreConfig {
  constructor(config) {
    this.config = config || {}
  }

  getObject(key) {
    return this.config ? this.config[key] : undefined
  }
}

// ---------------------------------------------------------------------------
// ExternalParameter
// ---------------------------------------------------------------------------
class ExternalParameter {
  getExtParam(key) {
    return this.getExtParams()[key]
  }
  getExtParams() {
    return freezeDeep(cloneDeep(extParams))
  }
  getProperties() {
    return freezeDeep(cloneDeep(properties))
  }
  getProperty(key) {
    return this.getProperties()[key]
  }
  setProperty(key, value) {
    if (typeof key !== 'string' || !key) {
      throw diagnosticError(
        'METHID_SETPROPERTY_VALIDATE_FAILED_IN_HVIGORFILE',
        'property key must be a non-empty string',
      )
    }
    properties[key] = value
    explicitProperties[key] = value
  }
  getStartParams() {
    return freezeDeep(cloneDeep(startParams))
  }
  getWorkspaceDir() {
    return projectRoot
  }
}

const externalParameter = new ExternalParameter()

// ---------------------------------------------------------------------------
// HvigorConfig & Node Descriptors
// ---------------------------------------------------------------------------
class HvigorNodeDescriptor {
  constructor(name, srcPath, children, parent) {
    this.name = name
    this.srcPath = srcPath
    this.children = children
    this.parent = parent
    this.extraOptions = new Map()
  }

  setChildNode(children) {
    this.children = children
  }
}

class HvigorConfig {
  constructor() {
    this.allChildrenNodeDescriptor = []
    this.rootNodeDescriptor = new HvigorNodeDescriptor(
      projectName,
      projectRoot,
      this.allChildrenNodeDescriptor,
      undefined,
    )
    const rawModules = Array.isArray(projectBuildProfile.modules) ? projectBuildProfile.modules : []
    for (const mod of rawModules) {
      const desc = new HvigorNodeDescriptor(mod.name, mod.srcPath, undefined, this.rootNodeDescriptor)
      this.allChildrenNodeDescriptor.push(desc)
    }
  }

  includeNode(name, srcPath, extraOptions) {
    if (typeof srcPath !== 'string' || !srcPath) {
      throw diagnosticError('SOME_PATH_NOT_FOUND', `Invalid module srcPath: ${String(srcPath)}`)
    }
    if (path.isAbsolute(srcPath)) {
      throw diagnosticError(
        'THE_SRCPATH_IS_NOT_A_RELATIVE_PATH',
        `srcPath '${srcPath}' for included node '${name}' must be a relative path`,
      )
    }
    const resolvedDir = path.resolve(projectRoot, srcPath)
    if (!fs.existsSync(resolvedDir)) {
      throw diagnosticError('SOME_PATH_NOT_FOUND', `Included node path not found: ${srcPath}`)
    }
    const desc = new HvigorNodeDescriptor(name, srcPath, undefined, this.rootNodeDescriptor)
    if (extraOptions && typeof extraOptions === 'object') {
      for (const key of Object.keys(extraOptions)) {
        if (Object.prototype.hasOwnProperty.call(extraOptions, key)) {
          desc.extraOptions.set(key, extraOptions[key])
        }
      }
    }
    this.allChildrenNodeDescriptor.push(desc)
    this.rootNodeDescriptor.setChildNode(this.allChildrenNodeDescriptor)
  }

  excludeNodeByName(name) {
    if (!this.allChildrenNodeDescriptor.some((d) => d.name === name)) {
      pushLog('warn', 'hvigor-config', `The Node to exclude '${name}' was not found.`)
    }
    this.allChildrenNodeDescriptor = this.allChildrenNodeDescriptor.filter((d) => d.name !== name)
    this.rootNodeDescriptor.setChildNode(this.allChildrenNodeDescriptor)
  }

  getAllNodeDescriptor() {
    return this.allChildrenNodeDescriptor
  }

  getRootNodeDescriptor() {
    return this.rootNodeDescriptor
  }

  getNodeDescriptorByName(name) {
    return this.allChildrenNodeDescriptor.find((d) => d.name === name)
  }
}

const hvigorConfig = new HvigorConfig()

// ---------------------------------------------------------------------------
// Global Lifecycle Hooks
// ---------------------------------------------------------------------------
const globalHooks = {
  configEvaluated: [],
  nodesInitialized: [],
  beforeNodeEvaluate: [],
  afterNodeEvaluate: [],
  nodesEvaluated: [],
}

async function runHookList(list, arg) {
  for (let i = 0; i < list.length; i++) {
    await list[i](arg)
  }
}

// ---------------------------------------------------------------------------
// OhosPluginId & System Plugins
// ---------------------------------------------------------------------------
const OhosPluginId = Object.freeze({
  OHOS_APP_PLUGIN: 'com.ohos.app',
  OHOS_HAP_PLUGIN: 'com.ohos.hap',
  OHOS_HAR_PLUGIN: 'com.ohos.har',
  OHOS_HSP_PLUGIN: 'com.ohos.hsp',
})

function makeSystemTaskFactory(pluginId, isFaMode) {
  const fn = function systemTaskFactory() {
    return { __arkdownSystemPlugin: true, pluginId, isFaMode }
  }
  fn.__arkdownSystemPluginFactory = true
  fn.pluginId = pluginId
  fn.isFaMode = isFaMode
  return fn
}

const appTasks = makeSystemTaskFactory(OhosPluginId.OHOS_APP_PLUGIN, false)
const hapTasks = makeSystemTaskFactory(OhosPluginId.OHOS_HAP_PLUGIN, false)
const hspTasks = makeSystemTaskFactory(OhosPluginId.OHOS_HSP_PLUGIN, false)
const harTasks = makeSystemTaskFactory(OhosPluginId.OHOS_HAR_PLUGIN, false)
const legacyAppTasks = makeSystemTaskFactory(OhosPluginId.OHOS_APP_PLUGIN, true)
const legacyHapTasks = makeSystemTaskFactory(OhosPluginId.OHOS_HAP_PLUGIN, true)
const legacyHarTasks = makeSystemTaskFactory(OhosPluginId.OHOS_HAR_PLUGIN, true)

// ---------------------------------------------------------------------------
// CoreProduct & Context Implementations
// ---------------------------------------------------------------------------
function resolveCurrentProductOpt() {
  const products = (projectBuildProfile && projectBuildProfile.app && projectBuildProfile.app.products) || []
  if (input.selectedProductName) {
    const matched = products.find((p) => p && p.name === input.selectedProductName)
    if (matched) return matched
  }
  return products[0] || { name: 'default' }
}

function createCoreProduct() {
  return {
    getProductName() {
      return resolveCurrentProductOpt().name || 'default'
    },
    getBundleName() {
      const prod = resolveCurrentProductOpt()
      if (projectOverrides.appOpt && projectOverrides.appOpt.bundleName) {
        return projectOverrides.appOpt.bundleName
      }
      if (prod.bundleName) return prod.bundleName
      return (appJson && appJson.app && appJson.app.bundleName) || ''
    },
    getBundleType() {
      const prod = resolveCurrentProductOpt()
      if (projectOverrides.appOpt && projectOverrides.appOpt.bundleType) {
        return projectOverrides.appOpt.bundleType
      }
      if (prod.bundleType) return prod.bundleType
      return (appJson && appJson.app && appJson.app.bundleType) || 'app'
    },
    getOutputArtifactName() {
      const prod = resolveCurrentProductOpt()
      return prod.output && prod.output.artifactName ? prod.output.artifactName : undefined
    },
  }
}

function createSdkDetails() {
  if (input.sdkDetailsError) {
    throw diagnosticError('ARKDOWN_HVIGOR_SDK_DETAILS_ERROR', String(input.sdkDetailsError))
  }
  const info = input.sdkDetails || {}
  return {
    isOhos: () => Boolean(info.isOhos),
    getSdkDir: () => String(info.sdkDir || ''),
    getSdkVersion: () => String(info.sdkVersion || ''),
    getEtsComponentVersion: () => String(info.etsComponentVersion || ''),
    getEtsComponentReleaseType: () => String(info.etsComponentReleaseType || 'Release'),
  }
}

function isProjectFaMode(systemIsFa) {
  return Boolean(systemIsFa || (projectBuildProfile && projectBuildProfile.apiType === 'faMode'))
}

function unsupportedDependencyQuery(methodName) {
  return () => {
    throw diagnosticError(
      'ARKDOWN_HVIGOR_DEPENDENCY_QUERY_UNSUPPORTED',
      `${methodName} is not supported during Hvigor configuration evaluation in Arkdown.`,
    )
  }
}

function createOhosProjectContext(systemIsFa) {
  const currentProduct = createCoreProduct()
  const buildRootPath = path.resolve(projectRoot, 'build')
  const ensureRootPkg = () => {
    if (!rootPackageJson) rootPackageJson = {}
    return rootPackageJson
  }
  return {
    getProjectName: () => projectName,
    getProjectPath: () => projectRoot,
    getBuildRootPath: () => buildRootPath,
    getBuildProductOutputPath: () => path.resolve(buildRootPath, 'outputs', currentProduct.getProductName()),
    getBuildMode: () => input.buildMode,
    getCurrentProduct: () => currentProduct,
    getBuildProfileOpt: () => cloneDeep(projectBuildProfile),
    setBuildProfileOpt(opt) {
      if (isProjectFaMode(systemIsFa)) {
        throw diagnosticError(
          'FA_MODE_NOT_SUPPORT_MODIFY_FILE',
          'FA mode does not support modifying buildProfile.',
        )
      }
      checkBuildProfile(projectBuildProfile, opt)
      checkModulesUnchanged(expectedModulesSnapshot, opt && opt.modules)
      projectBuildProfile = cloneDeep(opt)
    },
    getAppJsonOpt: () => cloneDeep(appJson),
    setAppJsonOpt(opt) {
      if (isProjectFaMode(systemIsFa)) {
        throw diagnosticError(
          'FA_MODE_NOT_SUPPORT_MODIFY_FILE',
          'FA mode does not support modifying app.json5.',
        )
      }
      appJson = cloneDeep(opt)
    },
    getDependenciesOpt: () => cloneDeep(rootPackageJson ? rootPackageJson.dependencies : undefined),
    setDependenciesOpt(deps) {
      validateDependencyObject(deps)
      ensureRootPkg().dependencies = cloneDeep(deps)
    },
    getDevDependenciesOpt: () => cloneDeep(rootPackageJson ? rootPackageJson.devDependencies : undefined),
    setDevDependenciesOpt(deps) {
      validateDependencyObject(deps)
      ensureRootPkg().devDependencies = cloneDeep(deps)
    },
    getDynamicDependenciesOpt: () =>
      cloneDeep(rootPackageJson ? rootPackageJson.dynamicDependencies : undefined),
    setDynamicDependenciesOpt(deps) {
      validateDependencyObject(deps)
      ensureRootPkg().dynamicDependencies = cloneDeep(deps)
    },
    getOverrides: () => cloneDeep(rootPackageJson ? rootPackageJson.overrides : undefined),
    setOverrides(overrides) {
      validateDependencyObject(overrides)
      ensureRootPkg().overrides = cloneDeep(overrides)
    },
    getSdkDetails: () => createSdkDetails(),
    isDebugLineEnable: () => Boolean(input.debugLine || extParams.debugLine === 'true'),
    getFastBuildApp: () => Boolean(resolveCurrentProductOpt()?.buildOption?.packOptions?.fastBuildApp),
    getAppWithSignedPkg: () => Boolean(resolveCurrentProductOpt()?.buildOption?.packOptions?.appWithSignedPkg),
    getAllModuleNameHash: () => {
      const names = Array.from(moduleStates.keys()).sort().join(',')
      return crypto.createHash('md5').update(names).digest('hex')
    },
    getOhpmDependencyInfo: unsupportedDependencyQuery('projectContext.getOhpmDependencyInfo'),
    getOhpmDependencyInfoV2: unsupportedDependencyQuery('projectContext.getOhpmDependencyInfoV2'),
    getAllDependencyInfo: unsupportedDependencyQuery('projectContext.getAllDependencyInfo'),
    getOhpmRemoteHspDependencyInfo: unsupportedDependencyQuery(
      'projectContext.getOhpmRemoteHspDependencyInfo',
    ),
    getOhpmRemoteHspDependencyInfoV2: unsupportedDependencyQuery(
      'projectContext.getOhpmRemoteHspDependencyInfoV2',
    ),
  }
}

function resolveModuleTargets(modState) {
  const projMod = (projectBuildProfile.modules || []).find((m) => m && m.name === modState.name)
  const rawTargets =
    (projMod && Array.isArray(projMod.targets) && projMod.targets.length > 0 && projMod.targets) ||
    (modState.buildProfile &&
      Array.isArray(modState.buildProfile.targets) &&
      modState.buildProfile.targets.length > 0 &&
      modState.buildProfile.targets) ||
    [{ name: 'default' }]
  return rawTargets
}

function createOhosModuleContext(modState, systemIsFa) {
  const currentProduct = createCoreProduct()
  const buildRootName = input.moduleBuildRootName || 'build'
  const isFa = () => Boolean(systemIsFa || (modState.buildProfile && modState.buildProfile.apiType === 'faMode'))
  const ensurePkg = () => {
    if (!modState.packageJson) modState.packageJson = {}
    return modState.packageJson
  }
  const moduleType = () => {
    const t = modState.moduleJson && modState.moduleJson.module && modState.moduleJson.module.type
    return t || 'entry'
  }
  const targetArtifactMap = () => {
    const map = new Map()
    const productName = currentProduct.getProductName()
    for (const t of resolveModuleTargets(modState)) {
      const targetName = t.name || 'default'
      const modTarget =
        modState.buildProfile &&
        Array.isArray(modState.buildProfile.targets) &&
        modState.buildProfile.targets.find((item) => item && item.name === targetName)
      const artifact =
        (modTarget && modTarget.output && modTarget.output.artifactName) ||
        (t.output && t.output.artifactName) ||
        `${modState.name}-${targetName}-${productName}`
      map.set(targetName, artifact)
    }
    return map
  }
  const buildTargetsList = () => {
    const productName = currentProduct.getProductName()
    return resolveModuleTargets(modState).map((t) => {
      const targetName = t.name || 'default'
      const buildProductDir = path.resolve(modState.root, buildRootName, productName)
      const outputDir = path.resolve(buildProductDir, 'outputs', targetName)
      return {
        getTargetName: () => targetName,
        getCurrentProduct: () => currentProduct,
        getBuildTargetOutputPath: () => outputDir,
        getBuildOption: () => resolveEffectiveTargetBuildOption(modState, targetName, t),
        getModulePathDetails: () => ({
          getModuleBuildPath: () => buildProductDir,
          getModuleBuildOutputPath: () => outputDir,
          getModuleBuildCachePath: () => path.resolve(buildProductDir, 'cache', targetName),
          getModuleBuildIntermediatesPath: () => path.resolve(buildProductDir, 'intermediates'),
        }),
      }
    })
  }

  return {
    getModuleName: () => modState.name,
    getModulePath: () => modState.root,
    getModuleType: () => moduleType(),
    getBuildProductRootPath: () =>
      path.resolve(modState.root, buildRootName, currentProduct.getProductName()),
    getBuildMode: () => input.buildMode,
    targets(callback) {
      if (typeof callback === 'function') {
        for (const target of buildTargetsList()) {
          callback(target)
        }
      }
    },
    getTargetArtifactNames: () => targetArtifactMap(),
    getTargetArtifactName: (targetName) => targetArtifactMap().get(targetName),
    getBuildProfileOpt: () => cloneDeep(modState.buildProfile || {}),
    setBuildProfileOpt(opt) {
      if (isFa()) {
        throw diagnosticError(
          'FA_MODE_NOT_SUPPORT_MODIFY_FILE',
          'FA mode does not support modifying buildProfile.',
        )
      }
      modState.buildProfile = cloneDeep(opt)
    },
    getModuleJsonOpt: () => cloneDeep(modState.moduleJson || { module: {} }),
    setModuleJsonOpt(opt) {
      if (isFa()) {
        throw diagnosticError(
          'FA_MODE_NOT_SUPPORT_MODIFY_FILE',
          'FA mode does not support modifying module.json5.',
        )
      }
      modState.moduleJson = cloneDeep(opt)
    },
    getDependenciesOpt: () => cloneDeep(modState.packageJson ? modState.packageJson.dependencies : undefined),
    setDependenciesOpt(deps) {
      validateDependencyObject(deps)
      ensurePkg().dependencies = cloneDeep(deps)
    },
    getDevDependenciesOpt: () =>
      cloneDeep(modState.packageJson ? modState.packageJson.devDependencies : undefined),
    setDevDependenciesOpt(deps) {
      validateDependencyObject(deps)
      ensurePkg().devDependencies = cloneDeep(deps)
    },
    getDynamicDependenciesOpt: () =>
      cloneDeep(modState.packageJson ? modState.packageJson.dynamicDependencies : undefined),
    setDynamicDependenciesOpt(deps) {
      validateDependencyObject(deps)
      ensurePkg().dynamicDependencies = cloneDeep(deps)
    },
    getVersion: () => (modState.packageJson ? modState.packageJson.version : undefined),
    setVersion(version) {
      if (typeof version !== 'string') {
        throw diagnosticError(
          'VERSION_IS_NOT_A_STRING',
          `Version must be a string, got ${typeof version}`,
        )
      }
      ensurePkg().version = version
    },
    loadCompilePlugin(pluginPath) {
      if (!pluginPath || typeof pluginPath !== 'string' || pluginPath.trim().length === 0) {
        throw diagnosticError('EMPTY_COMPILE_PLUGIN_PATH', 'Compile plugin path must not be empty.')
      }
      const resolved = path.isAbsolute(pluginPath)
        ? path.normalize(pluginPath)
        : path.resolve(modState.root, pluginPath)
      if (!fs.existsSync(resolved)) {
        throw diagnosticError('PLUGIN_PATH_NOT_FOUND', `Compile plugin path not found: ${resolved}`)
      }
      if (!resolved.endsWith('.ts')) {
        throw diagnosticError(
          'PLUGIN_FILE_MUST_END_WITH_TS',
          `Compile plugin file must end with .ts: ${resolved}`,
        )
      }
      compilePlugins.push({
        file: resolved,
        moduleName: modState.name,
        moduleRoot: modState.root,
        targetName: null,
      })
    },
    transformAbc() {
      throw diagnosticError(
        'ARKDOWN_HVIGOR_TRANSFORM_ABC_UNSUPPORTED',
        'moduleContext.transformAbc is not supported in Arkdown; use a compile plugin or Arkdown native pipeline instead.',
      )
    },
    getOhpmDependencyInfo: unsupportedDependencyQuery('moduleContext.getOhpmDependencyInfo'),
    getOhpmDependencyInfoV2: unsupportedDependencyQuery('moduleContext.getOhpmDependencyInfoV2'),
    getAllDependencyInfo: unsupportedDependencyQuery('moduleContext.getAllDependencyInfo'),
    getOhpmRemoteHspDependencyInfo: unsupportedDependencyQuery(
      'moduleContext.getOhpmRemoteHspDependencyInfo',
    ),
    getOhpmRemoteHspDependencyInfoV2: unsupportedDependencyQuery(
      'moduleContext.getOhpmRemoteHspDependencyInfoV2',
    ),
  }
}

// ---------------------------------------------------------------------------
// HvigorNode Implementation
// ---------------------------------------------------------------------------
class HvigorNode {
  constructor(name, nodePath, parentNode, classKind) {
    this._name = name
    this._path = path.resolve(nodePath)
    this._nodeDir = new NormalizedFile(this._path)
    this._parentNode = parentNode
    this._subNodes = []
    this._extraOptions = new Map()
    this._contextProviders = new Map()
    this._pluginIds = []
    this._configOpt = {}
    this._beforeHooks = []
    this._internalAfterHooks = []
    this._afterHooks = []
    this.classKind = classKind
  }

  getNodeName() {
    return this._name
  }
  getNodePath() {
    return this._path
  }
  getNodeDir() {
    return this._nodeDir
  }
  getParentNode() {
    return this._parentNode
  }
  subNodes(callback) {
    if (typeof callback === 'function') {
      for (const sub of this._subNodes) callback(sub)
    }
  }
  getSubNodeByName(name) {
    return this._subNodes.find((s) => s._name === name)
  }
  getContext(pluginId) {
    const provider = this._contextProviders.get(pluginId)
    return typeof provider === 'function' ? provider() : undefined
  }
  getAllPluginIds() {
    return this._pluginIds.slice()
  }
  getConfigOpt() {
    return new CoreConfig(this._configOpt)
  }
  addExtraOption(key, value) {
    this._extraOptions.set(key, value)
  }
  getExtraOption(key) {
    return this._extraOptions.get(key)
  }
  beforeNodeEvaluate(fn) {
    if (typeof fn === 'function') this._beforeHooks.push(fn)
  }
  afterNodeEvaluate(fn) {
    if (typeof fn === 'function') this._afterHooks.push(fn)
  }
  registerTask() {
    throw diagnosticError(
      'ARKDOWN_HVIGOR_CUSTOM_TASK_UNSUPPORTED',
      `node.registerTask is not supported in Arkdown (node '${this._name}'); custom Hvigor task DAGs have no native stage mapping.`,
    )
  }
  getTaskByName(name) {
    throw diagnosticError(
      'ARKDOWN_HVIGOR_CUSTOM_TASK_UNSUPPORTED',
      `node.getTaskByName('${String(name)}') is not supported in Arkdown; custom Hvigor task DAGs have no native stage mapping.`,
    )
  }
  getAllTasks() {
    throw diagnosticError(
      'ARKDOWN_HVIGOR_CUSTOM_TASK_UNSUPPORTED',
      `node.getAllTasks is not supported in Arkdown (node '${this._name}'); custom Hvigor task DAGs have no native stage mapping.`,
    )
  }

  _bindPluginContext(pluginId, contextProvider) {
    if (!this._pluginIds.includes(pluginId)) {
      this._pluginIds.push(pluginId)
    }
    if (typeof contextProvider === 'function') {
      this._contextProviders.set(pluginId, contextProvider)
    }
  }

  async _runBeforeHooks() {
    await runHookList(this._beforeHooks, this)
  }

  async _runInternalAfterHooks() {
    await runHookList(this._internalAfterHooks, this)
  }

  async _runAfterHooks() {
    await runHookList(this._afterHooks, this)
  }
}

// ---------------------------------------------------------------------------
// Node tree & Hvigor singleton
// ---------------------------------------------------------------------------
let rootNode = null
const subNodes = []
const nodeByScriptBase = new Map()

function registerNodeScriptPath(node) {
  const base = normalizePathKey(path.join(node._path, 'hvigorfile'))
  nodeByScriptBase.set(base, node)
}

function getNodeByScriptPath(scriptPath) {
  if (!scriptPath) {
    if (!rootNode) {
      throw diagnosticError('ROOT_NODE_NOT_INITIALIZED', 'The root node is not yet available for build.')
    }
    return rootNode
  }
  const base = normalizePathKey(stripLastExtension(scriptPath))
  const exact = nodeByScriptBase.get(base)
  if (exact) return exact
  const dirBase = normalizePathKey(path.join(path.dirname(path.resolve(scriptPath)), 'hvigorfile'))
  return nodeByScriptBase.get(dirBase)
}

const hvigor = {
  getRootNode() {
    if (!rootNode) {
      throw diagnosticError('HVIGOR_CONFIG_FILE_ERROR', 'The root node is not yet available for build.')
    }
    return rootNode
  },
  getAllNodes() {
    const root = this.getRootNode()
    return [...subNodes, root]
  },
  getNodeByName(name, classKind) {
    return this.getAllNodes().find(
      (node) => node._name === name && (classKind === undefined || node.classKind === classKind),
    )
  },
  getHvigorConfig: () => hvigorConfig,
  getParameter: () => externalParameter,
  getExtraConfig: () => extraConfigMap,
  getHvigorUserHome: () => input.hvigorUserHome || '',
  getHvigorVersion: () => '6.24.3',
  getCommandEntryTask: () => commandEntryTasks.slice(),
  isCommandEntryTask: (taskName) => commandEntryTasks.includes(taskName),
  configEvaluated(fn) {
    if (typeof fn === 'function') globalHooks.configEvaluated.push(fn)
  },
  nodesInitialized(fn) {
    if (typeof fn === 'function') globalHooks.nodesInitialized.push(fn)
  },
  beforeNodeEvaluate(fn) {
    if (typeof fn === 'function') globalHooks.beforeNodeEvaluate.push(fn)
  },
  afterNodeEvaluate(fn) {
    if (typeof fn === 'function') globalHooks.afterNodeEvaluate.push(fn)
  },
  nodesEvaluated(fn) {
    if (typeof fn === 'function') globalHooks.nodesEvaluated.push(fn)
  },
  taskGraphResolved() {
    throw diagnosticError(
      'ARKDOWN_HVIGOR_TASK_LIFECYCLE_UNSUPPORTED',
      'hvigor.taskGraphResolved is not supported in Arkdown; task graph lifecycle hooks have no native stage mapping.',
    )
  },
  buildFinished() {
    throw diagnosticError(
      'ARKDOWN_HVIGOR_TASK_LIFECYCLE_UNSUPPORTED',
      'hvigor.buildFinished is not supported in Arkdown; post-build task lifecycle hooks have no native stage mapping.',
    )
  },
  onWatchWorkerMessage() {
    throw diagnosticError(
      'ARKDOWN_HVIGOR_TASK_LIFECYCLE_UNSUPPORTED',
      'hvigor.onWatchWorkerMessage is not supported in Arkdown; Hvigor worker IPC hooks are not part of the native build model.',
    )
  },
}

const hvigorCore = {
  getParameter: () => externalParameter,
  getExtraConfig: () => extraConfigMap,
  getHvigorVersion: () => '6.24.3',
  getCommandEntryTasks: () => commandEntryTasks.slice(),
  isCommandEntryTask: (taskName) => commandEntryTasks.includes(taskName),
  getProject: () => rootNode,
  getHvigorNodeByScriptPath: (p) => getNodeByScriptPath(p),
  getParentNodeByScriptPath: (p) => {
    const n = getNodeByScriptPath(p)
    return n ? n.getParentNode() : undefined
  },
  getSubNodeByScriptPath: (p) => {
    const n = getNodeByScriptPath(p)
    return n ? n._subNodes.slice() : []
  },
}

const ClassTypeConst = Object.freeze({
  HVIGOR_PROJECT: 'hvigor_project',
  HVIGOR_MODULE: 'hvigor_module',
})

const virtualHvigorModule = {
  __esModule: true,
  hvigor,
  hvigorCore,
  hvigorConfig,
  getNode: getNodeByScriptPath,
  getHvigorNode: getNodeByScriptPath,
  HvigorLogger,
  Json5Reader,
  FileUtil,
  NormalizedFile,
  PathUtil,
  ClassTypeConst,
  isWindows: () => process.platform === 'win32',
  isMac: () => process.platform === 'darwin',
  isLinux: () => process.platform === 'linux',
  noop: () => {},
}

const virtualOhosPluginModule = {
  __esModule: true,
  OhosPluginId,
  appTasks,
  hapTasks,
  hspTasks,
  harTasks,
  legacyAppTasks,
  legacyHapTasks,
  legacyHarTasks,
}

Module._load = function patchedModuleLoad(request, parent, isMain) {
  if (request === '@ohos/hvigor') {
    return virtualHvigorModule
  }
  if (request === '@ohos/hvigor-ohos-plugin') {
    return virtualOhosPluginModule
  }
  if (
    typeof request === 'string' &&
    (request.startsWith('@ohos/hvigor/') || request.startsWith('@ohos/hvigor-ohos-plugin/'))
  ) {
    throw diagnosticError(
      'ARKDOWN_HVIGOR_INTERNAL_SUBPATH_UNSUPPORTED',
      `Internal subpath import '${request}' is not supported in Arkdown; import from '@ohos/hvigor' or '@ohos/hvigor-ohos-plugin' instead.`,
    )
  }
  if (trackingActive && typeof request === 'string' && !Module.isBuiltin(request)) {
    try {
      const resolved = origResolveFilename.call(Module, request, parent, isMain)
      if (
        typeof resolved === 'string' &&
        resolved.startsWith(projectRoot) &&
        !resolved.includes(`${path.sep}node_modules${path.sep}`)
      ) {
        recordTrackedFile(resolved)
      }
    } catch {
      // ignore resolution errors; origLoad will throw the real error
    }
  }
  return origLoad.call(Module, request, parent, isMain)
}

// ---------------------------------------------------------------------------
// Script execution helper
// ---------------------------------------------------------------------------
function executeBundledCjs(entryPath, code) {
  const resolved = path.resolve(entryPath)
  const mod = new Module(resolved, module)
  mod.filename = resolved
  mod.paths = Module._nodeModulePaths(path.dirname(resolved)).concat(Module.globalPaths)
  mod._compile(code, resolved)
  mod.loaded = true
  return mod.exports
}

function unwrapHvigorfileExport(rawExports) {
  if (rawExports && typeof rawExports === 'object' && 'default' in rawExports && rawExports.default !== undefined) {
    return rawExports.default
  }
  return rawExports
}

async function resolveSystemPlugin(system, node, fallbackPluginId, hasHvigorfile, filePath) {
  if (!hasHvigorfile) {
    return { pluginId: fallbackPluginId, isFaMode: false }
  }
  if (typeof system === 'function') {
    const res = await system(node)
    if (res && res.__arkdownSystemPlugin) return res
    if (system.__arkdownSystemPluginFactory) {
      return { pluginId: system.pluginId, isFaMode: Boolean(system.isFaMode) }
    }
  } else if (system && system.__arkdownSystemPlugin) {
    return system
  } else if (system && typeof system === 'object') {
    for (const key of Object.keys(system)) {
      const item = system[key]
      if (item && item.__arkdownSystemPlugin) return item
      if (typeof item === 'function' && item.__arkdownSystemPluginFactory) {
        return { pluginId: item.pluginId, isFaMode: Boolean(item.isFaMode) }
      }
    }
  }
  throw diagnosticError(
    'NO_SYSTEM_PLUGINS_WERE_FOUND_IN_HVIGORFILE',
    `No system plugins were found in ${filePath}. Export a valid system plugin from '@ohos/hvigor-ohos-plugin'.`,
  )
}

function bindCustomPlugins(plugins, node, filePath) {
  if (!plugins || (Array.isArray(plugins) && plugins.length === 0)) return
  if (!Array.isArray(plugins)) {
    pushLog('warn', 'configuration', `Invalid custom plugins config found in ${filePath}`)
    return
  }
  for (let i = 0; i < plugins.length; i++) {
    const plugin = plugins[i]
    if (!plugin || typeof plugin !== 'object' || typeof plugin.apply !== 'function') {
      pushLog(
        'warn',
        'configuration',
        `The plugin 'plugins[${i}]' in '${filePath}' is invalid and will not be loaded.`,
      )
      continue
    }
    const pluginId = typeof plugin.pluginId === 'string' ? plugin.pluginId : `custom-plugin-${i}`
    if (typeof plugin.pluginId !== 'string') {
      pushLog(
        'warn',
        'configuration',
        `The plugin 'plugins[${i}]' in '${filePath}' must contain a 'pluginId' with string type.`,
      )
    }
    if (typeof plugin.context === 'function') {
      node._bindPluginContext(pluginId, plugin.context.bind(plugin))
    } else if (!node._pluginIds.includes(pluginId)) {
      node._pluginIds.push(pluginId)
    }
    node._internalAfterHooks.push(async () => {
      await plugin.apply(node)
    })
  }
}

function inferDefaultModulePluginId(modState) {
  const mType = modState.moduleJson && modState.moduleJson.module && modState.moduleJson.module.type
  if (mType === 'har') return OhosPluginId.OHOS_HAR_PLUGIN
  if (mType === 'shared') return OhosPluginId.OHOS_HSP_PLUGIN
  return OhosPluginId.OHOS_HAP_PLUGIN
}

// ---------------------------------------------------------------------------
// Main Lifecycle Driver (single isolate; mirrors init.js + configuration.js)
// ---------------------------------------------------------------------------
async function main() {
  trackingActive = true

  // 1. Evaluate all hvigorconfig.{ts,js,cjs,mjs}
  for (const cfgScript of input.hvigorconfigScripts || []) {
    executeBundledCjs(cfgScript.path, cfgScript.code)
  }

  // 2. Run global configEvaluated hooks
  await runHookList(globalHooks.configEvaluated, hvigorConfig)

  // 3. Request deferred module bundles for any active descriptor whose normalized
  //    root path has not been preloaded yet — keeping this single V8 isolate
  //    alive so hvigorconfig.* and configEvaluated never run twice.
  const descriptors = hvigorConfig.getAllNodeDescriptor()
  const missingModules = []
  const seenMissingRoots = new Set()
  for (const desc of descriptors) {
    const resolvedRoot = normalizePathKey(path.resolve(projectRoot, desc.srcPath))
    if (!preloadedModulesByRoot.has(resolvedRoot) && !seenMissingRoots.has(resolvedRoot)) {
      seenMissingRoots.add(resolvedRoot)
      missingModules.push({ name: desc.name, srcPath: desc.srcPath })
    }
  }
  if (missingModules.length > 0) {
    trackingActive = false
    origWriteFileSync(
      outputPath,
      JSON.stringify({
        status: 'awaiting_module_bundles',
        pendingIncludedModules: missingModules,
        logs,
      }),
      'utf8',
    )
    origStderrWrite(`\n${input.resumeSentinel}\n`)
    await waitForResumeLine()
    const resumed = JSON.parse(origReadFileSync(resumePath, 'utf8'))
    for (const mod of resumed.modules || []) {
      preloadedModulesByRoot.set(normalizePathKey(mod.root), mod)
    }
    trackingActive = true
  }

  // 4. Materialize rootNode + subNodes & apply ProjectBuildProfileLoader.replaceTargets
  rootNode = new HvigorNode(projectName, projectRoot, undefined, ClassTypeConst.HVIGOR_PROJECT)
  registerNodeScriptPath(rootNode)

  if (!Array.isArray(projectBuildProfile.modules)) {
    projectBuildProfile.modules = []
  }

  for (const desc of descriptors) {
    const resolvedRoot = normalizePathKey(path.resolve(projectRoot, desc.srcPath))
    const preloaded = preloadedModulesByRoot.get(resolvedRoot)
    const subNode = new HvigorNode(desc.name, resolvedRoot, rootNode, ClassTypeConst.HVIGOR_MODULE)
    for (const [k, v] of desc.extraOptions.entries()) {
      subNode.addExtraOption(k, v)
    }
    subNodes.push(subNode)
    rootNode._subNodes.push(subNode)
    registerNodeScriptPath(subNode)

    moduleStates.set(desc.name, {
      name: desc.name,
      declaredSrcPath: desc.srcPath,
      root: resolvedRoot,
      buildProfile: preloaded && preloaded.buildProfile ? cloneDeep(preloaded.buildProfile) : null,
      moduleJson: preloaded && preloaded.moduleJson ? cloneDeep(preloaded.moduleJson) : null,
      packageJson: preloaded && preloaded.packageJson ? cloneDeep(preloaded.packageJson) : null,
      hvigorfile: preloaded ? preloaded.hvigorfile : null,
      buildOptionOverride: undefined,
    })

    // Sync included/replaced module + targets into projectBuildProfile.modules (replaceTargets)
    let entry = projectBuildProfile.modules.find((m) => m && m.name === desc.name)
    if (!entry) {
      entry = { name: desc.name, srcPath: desc.srcPath }
      projectBuildProfile.modules.push(entry)
    } else {
      entry.srcPath = desc.srcPath
    }
    const extraTargets = subNode.getExtraOption('targets')
    if (extraTargets !== undefined) {
      entry.targets = cloneDeep(extraTargets)
    }
  }
  const activeNames = new Set(descriptors.map((d) => d.name))
  projectBuildProfile.modules = projectBuildProfile.modules.filter((m) => m && activeNames.has(m.name))
  expectedModulesSnapshot = projectBuildProfile.modules.map((m) => ({
    name: m.name,
    srcPath: m.srcPath,
  }))

  // 5. Run global nodesInitialized hooks
  await runHookList(globalHooks.nodesInitialized, hvigor)

  // 6. Evaluate Root Node (evalProject)
  await runHookList(globalHooks.beforeNodeEvaluate, rootNode)
  await rootNode._runBeforeHooks()

  let rootExport = null
  let rootFilePath = path.join(projectRoot, 'hvigorfile.ts')
  if (input.rootHvigorfile) {
    rootFilePath = input.rootHvigorfile.path
    rootExport = unwrapHvigorfileExport(
      executeBundledCjs(input.rootHvigorfile.path, input.rootHvigorfile.code),
    )
  }

  let rootSystemSpec = null
  let rootPlugins = []
  if (rootExport && typeof rootExport === 'object' && 'system' in rootExport) {
    if (rootExport.config && typeof rootExport.config === 'object') {
      rootNode._configOpt = cloneDeep(rootExport.config)
      const ohosOverrides = rootExport.config.ohos && rootExport.config.ohos.overrides
      if (ohosOverrides && typeof ohosOverrides === 'object') {
        if (ohosOverrides.signingConfig !== undefined) {
          projectOverrides.signingConfig = cloneDeep(ohosOverrides.signingConfig)
        }
        if (ohosOverrides.appOpt !== undefined) {
          projectOverrides.appOpt = cloneDeep(ohosOverrides.appOpt)
        }
      }
    }
    rootSystemSpec = await resolveSystemPlugin(
      rootExport.system,
      rootNode,
      OhosPluginId.OHOS_APP_PLUGIN,
      Boolean(input.rootHvigorfile),
      rootFilePath,
    )
    rootPlugins = rootExport.plugins || []
  } else {
    rootSystemSpec = await resolveSystemPlugin(
      rootExport,
      rootNode,
      OhosPluginId.OHOS_APP_PLUGIN,
      Boolean(input.rootHvigorfile),
      rootFilePath,
    )
  }

  const appContext = createOhosProjectContext(rootSystemSpec.isFaMode)
  rootNode._bindPluginContext(rootSystemSpec.pluginId, () => appContext)
  bindCustomPlugins(rootPlugins, rootNode, rootFilePath)

  // Strict 3-tier root afterNodeEvaluate:
  // Tier 1: plugins[].apply(rootNode)
  // Tier 2: hvigor.afterNodeEvaluate(rootNode)
  // Tier 3: rootNode.afterNodeEvaluate(rootNode)
  await rootNode._runInternalAfterHooks()
  await runHookList(globalHooks.afterNodeEvaluate, rootNode)
  await rootNode._runAfterHooks()

  // 7. Evaluate Submodule Nodes (evalSubModules)
  for (const subNode of subNodes) {
    const modState = moduleStates.get(subNode._name)
    await runHookList(globalHooks.beforeNodeEvaluate, subNode)
    await subNode._runBeforeHooks()

    let modExport = null
    let modFilePath = path.join(subNode._path, 'hvigorfile.ts')
    if (modState.hvigorfile) {
      modFilePath = modState.hvigorfile.path
      modExport = unwrapHvigorfileExport(
        executeBundledCjs(modState.hvigorfile.path, modState.hvigorfile.code),
      )
    }

    const defaultPluginId = inferDefaultModulePluginId(modState)
    let modSystemSpec = null
    let modPlugins = []
    if (modExport && typeof modExport === 'object' && 'system' in modExport) {
      if (modExport.config && typeof modExport.config === 'object') {
        subNode._configOpt = cloneDeep(modExport.config)
        const buildOptOverride =
          modExport.config.ohos &&
          modExport.config.ohos.overrides &&
          modExport.config.ohos.overrides.buildOption
        if (buildOptOverride !== undefined) {
          modState.buildOptionOverride = cloneDeep(buildOptOverride)
        }
      }
      modSystemSpec = await resolveSystemPlugin(
        modExport.system,
        subNode,
        defaultPluginId,
        Boolean(modState.hvigorfile),
        modFilePath,
      )
      modPlugins = modExport.plugins || []
    } else {
      modSystemSpec = await resolveSystemPlugin(
        modExport,
        subNode,
        defaultPluginId,
        Boolean(modState.hvigorfile),
        modFilePath,
      )
    }

    const modContext = createOhosModuleContext(modState, modSystemSpec.isFaMode)
    subNode._bindPluginContext(modSystemSpec.pluginId, () => modContext)
    bindCustomPlugins(modPlugins, subNode, modFilePath)

    // Strict 3-tier module afterNodeEvaluate:
    // Tier 1: plugins[].apply(subNode)
    // Tier 2: hvigor.afterNodeEvaluate(subNode)
    // Tier 3: subNode.afterNodeEvaluate(subNode)
    await subNode._runInternalAfterHooks()
    await runHookList(globalHooks.afterNodeEvaluate, subNode)
    await subNode._runAfterHooks()
  }

  // 8. Global nodesEvaluated hooks
  await runHookList(globalHooks.nodesEvaluated, hvigor)

  // Final product & module invariant check (in case hooks mutated outside setBuildProfileOpt)
  checkBuildProfile(originalProjectBuildProfile, projectBuildProfile)
  checkModulesUnchanged(expectedModulesSnapshot, projectBuildProfile && projectBuildProfile.modules)

  trackingActive = false

  const evaluatedModules = subNodes.map((subNode) => {
    const state = moduleStates.get(subNode._name)
    return {
      name: state.name,
      declaredSrcPath: state.declaredSrcPath,
      root: state.root,
      buildProfile: state.buildProfile,
      moduleJson: state.moduleJson,
      packageJson: state.packageJson,
      buildOptionOverride:
        state.buildOptionOverride === undefined ? null : state.buildOptionOverride,
    }
  })

  const response = {
    status: 'ok',
    projectBuildProfile,
    appJson,
    rootPackageJson,
    projectOverrides,
    modules: evaluatedModules,
    compilePlugins,
    properties,
    explicitProperties,
    scriptFiles: Array.from(trackedFiles).sort(),
    envReads,
    logs,
  }
  origWriteFileSync(outputPath, JSON.stringify(response), 'utf8')
}

main().catch((err) => {
  trackingActive = false
  const code = (err && err.code) || 'ARKDOWN_HVIGOR_CONFIG_EVAL_ERROR'
  const message = (err && err.message) || String(err)
  try {
    origWriteFileSync(
      outputPath,
      JSON.stringify({
        status: 'error',
        code: String(code),
        message: String(message),
        stack: err && err.stack ? String(err.stack) : undefined,
        logs,
      }),
      'utf8',
    )
  } catch {
    origStderrWrite(`${code}: ${message}\n`)
    process.exitCode = 1
  }
})
