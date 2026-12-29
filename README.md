# arkdown

`arkdown` is a Rust-based build tool for OpenHarmony projects. It builds ArkTS/TypeScript projects into
HAP, HSP, HAR, APP, and test outputs, using OXC for source transforms and Rolldown for bundling. `packages/arkdown`
is the only supported entry point and provides both the npm CLI and Node.js API.

## Architecture

```mermaid
flowchart LR
    A["packages/arkdown<br/>JS CLI / Node.js API"] --> N["typed N-API services"]
    N --> B["BuildCoordinator"]
    B --> C["BuildSession<br/>config, SDK, project snapshots"]
    C --> D["Resolve and transform<br/>arkdown-resolver + OXC"]
    D --> E["Bundle<br/>Rolldown + built-in plugins"]
    B --> F["Profile and resources"]
    E --> G["arkdown-abc<br/>ABC bytecode"]
    F --> H["Package and sign"]
    G --> H
    H --> I["HAP / HSP / HAR / APP"]
```

The Rust crates under `crates/` are internal implementations of the individual build domains;
`arkdown-abc` owns typed bytecode plans, SDK handoff manifests, and `es2abc` execution, while
`arkdown-native` owns CMake/Ninja planning, native-library processing, strip/binxo, and debug-symbol
artifacts. These are direct implementations of source-observed build behavior, not Hvigor
compatibility layers. Internal Hvigor facades, wrappers, aliases, and parallel legacy paths are
forbidden; only the public TS/JS plugin ABI may retain compatibility code at the JS/N-API boundary.
`arkdown-build` owns typed build requests, module selection, build-application layout,
pre-build validation, intermediate artifact handoffs, code-resource copying, the build coordinator,
watch execution, and package/sign orchestration. `arkdown-pack` owns archive construction and
pre-package validation. `packages/arkdown` owns only the public JS/N-API entry point, value
conversion, asynchronous handoff, diagnostics serialization, and live TS/JS plugin handles.
The npm JavaScript CLI is the only command-line entry: Rust crates must not add binaries, argv
parsers, command-line lifecycle APIs, or Rust `cmd`/`BuildCommand` facades. N-API accepts typed
service requests only.

## Parity testing against a real hvigor

The fixture matrix under `tests/fixtures/` is compared artifact-by-artifact against
a real DevEco-bundled `hvigorw`. Point the harness at that executable directly:

```sh
ARKDOWN_PARITY_HVIGORW=/path/to/command-line-tools/bin/hvigorw \
ARKDOWN_PARITY_STRICT=1 \
cargo test -p arkdown-napi --test hvigor_parity -- --test-threads=1
```

Strict mode has no allowlist or compatibility exception: every normalized
artifact report must be equal. The current status, exact remaining gaps, and
release gates are recorded in
[`meta/tasks/TASK-OXC-ROLLDOWN-HVIGOR-REPLACEMENT.md`](meta/tasks/TASK-OXC-ROLLDOWN-HVIGOR-REPLACEMENT.md).

## Usage

### Performance

Measured on 2026-12-29 with an Apple M2 Pro (12 CPU cores, 16 GiB RAM), macOS 15.6.1,
Node.js 22.23.2, Rust 1.101.0 (pinned in `rust-toolchain.toml`), and DevEco Studio 26.0.0.821
/ HarmonyOS API 26. Builds use a release-mode native binding and produce a signed,
ASan-enabled debug HAP (`--ohos-debug-asan` / `-p ohos-debug-asan=true`) with native debug
symbols retained.

| Implementation | After public clean | Unchanged-source rebuild | Peak tree RSS, cold / hot | Peak tree physical footprint, cold / hot |
| --- | ---: | ---: | ---: | ---: |
| Hvigor 6.26.4 | 502.28 s | 8.52 s | 3.31 / 0.96 GiB | 10.95 / 0.79 GiB |
| Arkdown, full checker with cached stages | 69.69 s | 16.23 s | 2.27 / 0.42 GiB | 2.57 / 0.35 GiB |
| Arkdown `--skip-checker` | 61.19 s | 15.47 s | 2.06 / 0.43 GiB | 2.54 / 0.37 GiB |

The input is a production HarmonyOS application with 12,816 compiled module inputs (11,790
ETS, 548 TypeScript, and 470 JavaScript files, plus 8 bytecode HAR ABC inputs, including 27
entry-module ETS files) and custom Hvigor lifecycle and compile plugins. Arkdown cold/hot
values are medians of two cold/hot pairs measured in alternating order (`--skip-checker`
cold 61.84/60.54 s, full cold 68.82/70.56 s; hot 15.45/15.48 s and 15.50/16.96 s). Hvigor
was measured as one cold/hot pair. Each cold run follows the implementation's public `clean`;
hot runs repeat unchanged inputs in a new process. Dependencies, SDK files, and the OS page
cache remain available. Hvigor runs without its daemon, with parallel and incremental builds
enabled. Process-tree memory is sampled every 100 ms (RSS) and 1 s (physical footprint);
Node uses `--max-old-space-size=8192`. RSS and macOS physical footprint are separate
measurements. Cold wall time is I/O-dominated and varies between runs, so the alternating
pair is the controlled comparison. `--skip-checker` is faster because it omits diagnostics
while retaining transform type facts: median cold Bundling is 25.28 s versus 32.23 s for
the full checker.

In the current pair, Arkdown uses 86.1% less cold-build time (7.2x) and 76.5% less peak
cold-build physical footprint than Hvigor, with 31.6% lower cold-build RSS. Its
unchanged-source rebuild is 1.90 times slower, while using 56.8% less RSS and 55.3% less
physical footprint.

Successful checking, packaging, and signing are reused on unchanged inputs. Compile cache
hits verify the generated SDK input files as well as bytecode and source maps; removed or
modified outputs trigger rebuilding. Content hashing runs in parallel with bounded read
buffers. The latest Arkdown hot stages take 7.24 s for preparing the project, 2.80 s for
profiles/resources, 0.58 s for bundling, 0 s for ABC, and 6.17 s for packaging/signing
including content validation.

### Prerequisites

- Node.js 18 or later
- An OpenHarmony or HarmonyOS SDK
- `OHOS_SDK_HOME`, `OHOS_BASE_SDK_HOME`, or `DEVECO_SDK_HOME` pointing to the SDK root

### Install

```sh
npm install @ohos-rs/arkdown
```

The package does not install or emulate `@ohos/hvigor`. Hvigor is used only as
the source-observed behavioral reference. Verified build behavior is implemented
directly by its Rust owner; internal Hvigor facades, wrappers, aliases, re-exports,
and parallel legacy paths are forbidden. The sole compatibility boundary is the
public TS/JS compile-plugin ABI at the JavaScript/N-API edge.

### CLI

Build a HAP from an OpenHarmony project:

```sh
npx arkdown build --project ./my-app --target hap --mode debug
```

Builds print stage progress, stage durations, artifact paths, and total elapsed time by default.
Interactive terminals show an animated progress bar with the number of completed stages and the
current stage's elapsed time. The bar advances when a stage finishes; it measures completed stages,
not elapsed-time percentage. CI, redirected output, `TERM=dumb`, and `--clearScreen false` retain
the persistent stage logs.
The final `Build outputs` summary lists all deliverables published by this invocation: unsigned
and signed packages, HSP interface HAR/TGZ files, source maps, pack metadata, and collected symbols
when enabled. Paths are deduplicated and sorted; files left over from other builds are excluded.
The summary heading, output paths, and completion message are highlighted in bold on color terminals.
Like Vite/Rolldown, `--logLevel info` is the default; use `--logLevel debug` for detailed
diagnostics, `warn` or `error` to reduce output, or `silent` (also `--silent`) to suppress it.
`--log-level` and `-l` are aliases. Failed builds still exit with code 1 in silent mode.
Progress updates in place only on a terminal outside CI; redirected output uses plain lines.
Pass `--clearScreen false` to keep progress lines on a terminal, too.
Terminal output uses cyan for progress and artifact paths, green for completed stages and
success summaries, yellow for warnings, red for errors, and gray for debug logs and timings.
CI, redirected streams, and `TERM=dumb` use plain text by default. A non-empty `NO_COLOR`
disables color; `FORCE_COLOR=0` also disables it, while `FORCE_COLOR=1` enables it even in CI
or redirected output. `NO_COLOR` takes precedence. Color detection is independent for stdout
and stderr, and `--clearScreen false` does not disable color.

`build --target` accepts `hap`, `hsp`, `har`, `app`, or `test`. Both `build` and `check` accept `--mode`
with `debug` (the default), `release`, `test`, or a name declared in `app.buildModeSet`.
Use `--module`, `--product`, and `--build-target-name` to select a configuration. Run `npx arkdown build --help` for
the complete option list. Pass `--enable-zig` to compile native C/C++ sources with `zig cc` and `zig c++`;
the Zig executable must be available on `PATH`. ArkUI-X builds opt in with `--crossplatform`; add
`--ignore-crossplatform-check` only when `11706007` should be reported as a warning instead of an error.
Use `--skip-checker` for an explicit package-first build that omits ArkTS linter and TypeScript
diagnostics. Arkdown still queries the type facts required by OXC transforms, so generated behavior
for `@ObjectLink`, imported builders, annotations, and enums remains unchanged. Use `--skip-linter`
to disable built-in ArkTS linter checks during build while keeping TypeScript diagnostics and
transform type facts: pass `--skip-linter` without a value to disable all linter rules, or pass one
or more rule names (for example `--skip-linter arkts-no-var` or
`--skip-linter arkts-no-var,arkts-no-any-unknown`) to disable only those rules. Run
`npx arkdown build --help` for the complete list of built-in ArkTS linter rules. The standalone
`check` command always performs full validation. Its `--target` selects the artifact kind
(`hap` by default, `hsp`, or `har`). Use `--build-target-name` for a named module target.
For example, to check the `lite` target of the `entry` module for the `pro` product, run

```sh
npx arkdown check --project . --module entry --target hap --product pro --build-target-name lite --mode release
```

The equivalent JS call is
`await check({ project: '.', module: 'entry', target: 'hap', product: 'pro', buildTargetName: 'lite', mode: 'release' })`.

The selected product's `arkTSVersion` chooses ArkTS 1.1 or 1.2; products that
omit it retain the 1.1 schema default. `--arkts-version` is an explicit build
override. ArkTS 1.2 requires an SDK containing the complete `ets/static`
toolchain. Arkdown supports pure static, pure dynamic, and mixed static/dynamic
1.2 modules; mixed HAP/HSP output carries both `modules_static.abc` and
`modules.abc`. The current QEMU packaged SDK does not publish `ets/static`, and
static bytecode obfuscation additionally requires its `ark_guard` executable.
See the replacement plan for the source-backed execution model and validation
gates.

### Sign an installer APP for HarmonyOS PCs

For local distribution, request a [Developer ID certificate and Developer ID release
profile](https://developer.huawei.com/consumer/cn/doc/HarmonyOS-Guides/ide-hmos-publish-app/)
in AppGallery Connect. The profile must match the product's bundle name and
certificate. In DevEco Studio, open **File → Project Structure → Signing Configs**
and configure manual signing with the matching keystore, alias, passwords,
certificate and profile.

Merge the following fields into the existing project `build-profile.json5`.
Keep the encrypted values generated by DevEco Studio. The product's
`signingConfig` must match the `name` of the entry in `app.signingConfigs`.

```json5
{
  app: {
    signingConfigs: [{
      name: "localInstall",
      type: "HarmonyOS",
      material: {
        storeFile: "./signing/release.p12",
        storePassword: "<encrypted keystore password>",
        keyAlias: "<key alias>",
        keyPassword: "<encrypted key password>",
        certpath: "./signing/developer-id.cer",
        profile: "./signing/developer-id-release.p7b",
        signAlg: "SHA256withECDSA"
      }
    }],
    products: [{
      name: "default",
      runtimeOS: "HarmonyOS",
      signingConfig: "localInstall",
      buildOption: { packOptions: { installerMode: true } }
    }]
  }
}
```

Relative file paths resolve from the project root. Keep DevEco's matching
`material/` directory next to the keystore (`./signing/material/` above).
Both password fields require DevEco ciphertext. Keep signing files, password
values and the material directory out of version control.

Use a Stage project with `bundleType` set to `app` and `2in1` in each module's
`deviceTypes`. Select an SDK whose packing tool supports `--mode installer`.
Keep `fastBuildApp`, `buildAppSkipSignHap` and `appWithSignedPkg` disabled,
omit `ohos.align.deviceTypes` and leave signing enabled.

```sh
npx arkdown build --target app --product default --mode release
```

Arkdown signs the HAPs and HSPs, preserves their bytes under `Contents/` and
signs the outer APP containing the SDK-generated `manifest.json`. Use the
signed APP in `build/outputs/default/` for local installation. Set
[`installerMode`](https://developer.huawei.com/consumer/cn/doc/HarmonyOS-Guides/ide-hmos-hvigor-build-profile-app/)
to `false` or omit it to restore the standard APP layout.

### IDE hot reload

For a debug Stage HAP or HSP using ArkTS 1.1, esmodule and API 9 or later,
put the IDE handoff in the module's `build/config/buildConfig.json`. Paths
can be absolute or relative to the project root. Give each module separate
baseline and patch directories.

```json
{
  "patchConfig": {
    "mode": "hotReload",
    "oldMapFilePath": "entry/ide/base",
    "changedFileList": "entry/ide/changedFileList.json",
    "patchAbcPath": "entry/ide/patch",
    "removeChangedFileListInSdk": "true"
  }
}
```

Use the `symbolMap.map` from the matching deployed debug build. To prepare
a new baseline before editing, run the first command below. It writes
`modules.abc`, `sourceMaps.map` and `symbolMap.map` to `oldMapFilePath`.
The IDE owns packaging and deployment. After editing an existing source,
write the change list and run the second command.

```sh
npx arkdown build --project . --module entry --action hot-reload-baseline
npx arkdown build --project . --module entry --action hot-reload
```

For example, `{"modifiedFiles":["pages/Index.ets"],"removedFiles":[]}`
selects the page relative to the module's ETS root. When present,
`modifiedFilesV2` takes precedence and accepts entries with an absolute
`filePath`. A single run leaves the IDE list intact. It reads the baseline
symbol table and emits fresh `modules.abc` and `sourceMaps.map` for just
the selected files in `patchAbcPath`.

The CLI prints the reload mode and output paths. The Node.js `build` result
exposes `reloadMode` (`baseline`, `hotReload` or `coldReload`) and `artifacts`.
Only a successful `hotReload` result identifies a stateful patch. To use a
persistent watcher, choose `hot-reload-compile` or `hot-reload-build`.
Cold reload requires an explicit `cold-reload` action and `coldReload`
configuration.

On failure, ignore any previous outputs. The CLI exits with a nonzero
status and the JS promise rejects. Use the diagnostic to choose the next step.

| Diagnostic | IDE action |
| --- | --- |
| `ARKDOWN_HOT_RELOAD_BASELINE_MISSING` | Supply the matching debug symbol table. |
| `ARKDOWN_HOT_RELOAD_NO_CHANGES` | Skip deployment. |
| `ARKDOWN_HOT_RELOAD_PATCH_MODE` | Check the configured mode. Hot reload never switches to cold reload automatically. |
| `ARKDOWN_HOT_RELOAD_RESTART_REQUIRED` | Rebuild and restart for changes such as JSON, resources or files outside the compiled graph. |
| `ARKDOWN_RELOAD_REINSTALL_REQUIRED` | Reinstall after deletions or renames. A nonempty `removedFiles` blocks the whole one-shot hot, cold or QuickFix request. |

### BuildProfile overrides

Project-wide compile-time constants can be declared in `arkdown.config.toml`:

```toml
[build-profile]
FEATURE_FLAG = true
API_HOST = "https://example.com"
RETRY_COUNT = 3
```

These values override same-named fields from the effective
`buildOption.arkOptions.buildProfileFields` configuration after product,
module, target, and build-script options are merged. Values must be strings,
numbers, or booleans. The legacy `arkdown.config.json` file is used only when
`arkdown.config.toml` is absent.

### Node.js API

```js
const { build } = require("@ohos-rs/arkdown");

const result = await build({
  project: "./my-app",
  target: "hap",
  mode: "debug",
});

console.log(result.artifacts);
```

The API returns the same complete output list in `result.artifacts`. It accepts the same `logLevel`
values and an optional synchronous `onLog(log)` callback that replaces default console output.
Each log has `level`, `message`, `target`, and structured
`fields`; stage events use `fields.source === "rust_stage"` with `phase` (`start`/`end`),
`step`, `total`, `label`, and an `elapsed_ms` duration on completion. Filters and callbacks are
scoped to each build, including plugin logs. Logs are delivered before the build promise settles.
Color is added only when rendering to the console; `onLog` receives the original structured data.
`ARKDOWN_LOG` (or `RUST_LOG`) can further narrow native diagnostics by tracing target; it does
not override `logLevel`. Build logs are no longer persisted implicitly under `.hvigor`.

### TS/JS plugins

The JavaScript API and CLI plugin options accept JavaScript, MJS, CJS, TS,
MTS, and CTS plugin modules. TypeScript plugin modules are compiled by OXC and
Rolldown; JavaScript remains only the live function/context compatibility
boundary while Rust owns plugin ordering, watch events, cache state, and build
lifecycle scheduling.

For ArkTS 1.1 Stage/ESMODULE builds, graph hooks (`buildStart`, `resolveId`,
`load`, `transform`, `moduleParsed`, `buildEnd`), Hvigor lifecycle hooks, cache
hooks, and `watchChange` are active. `watchChange` receives `{ event: 'create'
| 'update' | 'delete' }` before the next `beforeBuild`. Rollup output hooks such
as `renderChunk`, `generateBundle`, and `writeBundle` are accepted for plugin
source compatibility but remain dormant because the upstream ESMODULE path
sets `generateModuleGraphOnly` and `disableGenerateBundle`; Arkdown must not
manufacture JavaScript chunks merely to invoke them.

The only executable entrypoint is `js/arkdown-cli.js`. Rust exposes typed N-API
build/check/clean services and must not add a binary, argv parser, CLI install
mode, process monitor, runtime-report lifecycle, or other CLI-shaped export.
Rust may keep internal structured tracing; JavaScript owns CLI formatting,
stdio policy, process lifecycle, and exit codes.

### Build from source

```sh
cd packages/arkdown
pnpm install
pnpm build
pnpm test
```

Run `pnpm lint` (oxlint) and `pnpm format:check` (oxfmt) from
`packages/arkdown`; `pnpm lint:fix` and `pnpm format` apply fixes. From the
repository root, run `cargo fmt --all --check`,
`cargo clippy --locked --workspace --all-targets -- -D warnings`, and
`cargo test --locked --workspace --lib --tests`.

CI installs OpenHarmony SDK 6.0 and a local mock component for the vendor
checker callback ABI, then runs Clippy, Rust tests, and native Node
integration tests on Linux, macOS, and Windows. The SDK compiler, resource
processor, and packaging tools execute normally. To run the Node integration
suite locally, build the binding, configure `OHOS_SDK_HOME`, enable
`ARKDOWN_NATIVE_CHECKER_E2E`, `ARKDOWN_NATIVE_PLUGIN_E2E`,
`ARKDOWN_NATIVE_CACHE_E2E`, and `ARKDOWN_NATIVE_WATCH_E2E` with value `1`, then
run `pnpm test:e2e`.

For a public SDK without vendor checker plugins, install the test callback
component with `node packages/arkdown/scripts/prepare-test-sdk.cjs` from the
repository root, pointing `OHOS_SDK_HOME` at an SDK dedicated to testing.

All CI and npm publication jobs use GitHub-hosted runners. Publication waits
for lint, the Linux/macOS/Windows Rust and native integration checks, and the
platform package checks. Strict Hvigor parity remains a local test using the
DevEco-bundled `hvigorw` executable, as described above.

### Release

Update the version in `packages/arkdown/package.json` and
`packages/arkdown/Cargo.toml`. Refresh `Cargo.lock` and its SHA-256 digest in
`licenses/dependencies.json`. From `packages/arkdown`, run
`pnpm exec napi build --platform -- --locked` to regenerate the version checks
in `index.js` and `pnpm exec napi version` to synchronize the platform manifests.

For a stable release, use `release: Publish Arkdown <version>` as the PR title
and keep it as the squash commit subject. A push to `main` with this prefix
publishes all four npm packages after the `CI` workflow passes its checks.
Prereleases and dry runs use the `CI` workflow dispatch inputs
`publish_package`, `dist_tag`, `version`, and `dry_run`.

The npm trusted publisher for `@ohos-rs/arkdown` and each platform package must
name `publish.yml` as the workflow file. Publishing stays in that file;
`npm publish` must not move to a reusable `workflow_call` file because npm
validates the calling workflow name.

The ArkTS checker is tsrs, fetched by Cargo from `ohos-rs/tsrs` with a full
Git `rev` in the workspace dependencies and `Cargo.lock`. Cargo links
`tsrs_api`, `tsrs_core` and `tsrs_vfs` directly into the N-API binding with the
pinned Rust toolchain. Typed snapshots, diagnostics and type facts stay in
process; SDK CommonJS callbacks use the existing JavaScript host. Compiler
programs use `noEmit`. The previous Go checker and executable transport are removed.
Release builds use Cargo `--locked`. Platform package assembly includes the
compiler license and notices; the dependency revision stays in Cargo manifests. The N-API
binding embeds the standard libraries; no separate compiler executable is shipped.

## License

Original arkdown code is dual-licensed under the [MIT License](LICENSE-MIT) or
the [Apache License, Version 2.0](LICENSE-APACHE), at your option
(`MIT OR Apache-2.0`). Third-party material retains its original license.

[Third-party notices](THIRD_PARTY_NOTICES.md) identify the compiler, bundler,
signing dependencies, and OpenHarmony source references. Their license texts
and upstream notices are included in `licenses/` and distributed with the
main npm package and its native platform packages.
