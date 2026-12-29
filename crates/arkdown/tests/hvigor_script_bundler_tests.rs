use arkdown::HvigorScriptBundler;

#[tokio::test]
async fn bundles_local_ts_and_json_helpers_while_keeping_hvigor_and_node_external() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    std::fs::create_dir_all(root.join("hvigor")).expect("hvigor dir");

    let meta_path = root.join("hvigor/meta.json");
    std::fs::write(&meta_path, r#"{"tag":"local-json-tag"}"#).expect("write meta.json");

    let helper_path = root.join("hvigor/signing-helper.ts");
    std::fs::write(
        &helper_path,
        r#"
        import meta from './meta.json';
        export interface SignInfo { alias: string; tag: string; }
        export function buildSignInfo(alias: string): SignInfo {
            return { alias, tag: meta.tag };
        }
        "#,
    )
    .expect("write helper.ts");

    let entry_path = root.join("hvigorfile.ts");
    std::fs::write(
        &entry_path,
        r#"
        import fs from 'node:fs';
        import { getNode } from '@ohos/hvigor';
        import { appTasks } from '@ohos/hvigor-ohos-plugin';
        import { buildSignInfo } from './hvigor/signing-helper';

        const info = buildSignInfo('releaseKey');
        void fs;
        void getNode;
        export const evaluatedInfo = info;
        export default { system: appTasks, plugins: [] };
        "#,
    )
    .expect("write hvigorfile.ts");

    let bundled = HvigorScriptBundler::new(&entry_path)
        .bundle()
        .await
        .expect("bundle hvigorfile.ts");

    // Local TS and JSON helpers are inlined into the CJS chunk
    assert!(bundled.code.contains("local-json-tag"));
    assert!(bundled.code.contains("releaseKey"));
    // External packages remain require(...) calls
    assert!(bundled.code.contains("@ohos/hvigor"));
    assert!(bundled.code.contains("@ohos/hvigor-ohos-plugin"));
    assert!(bundled.code.contains("node:fs"));

    // bundled_files contains all transitive local files and zero virtual \0 IDs
    let canon = |p: &std::path::Path| arkdown_path::canonicalize_or_owned(p);
    assert!(
        bundled.bundled_files.contains(&canon(&entry_path)),
        "missing entry_path in {:?}",
        bundled.bundled_files
    );
    assert!(
        bundled.bundled_files.contains(&canon(&helper_path)),
        "missing helper_path in {:?}",
        bundled.bundled_files
    );
    assert!(
        bundled.bundled_files.contains(&canon(&meta_path)),
        "missing meta_path in {:?}",
        bundled.bundled_files
    );
    assert!(bundled
        .bundled_files
        .iter()
        .all(|p| !p.to_string_lossy().starts_with('\0')));
    assert!(bundled
        .bundled_file_hashes
        .contains_key(&canon(&entry_path)));
    assert!(bundled
        .bundled_file_hashes
        .contains_key(&canon(&helper_path)));
    assert!(bundled.bundled_file_hashes.contains_key(&canon(&meta_path)));
}

#[tokio::test]
async fn inlines_dynamic_imports_into_single_cjs_chunk() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    std::fs::create_dir_all(root.join("hvigor")).expect("hvigor dir");

    let dyn_helper = root.join("hvigor/dyn-helper.ts");
    std::fs::write(
        &dyn_helper,
        "export const DYNAMIC_VALUE = 'lazy-loaded-ok';\n",
    )
    .expect("write dyn-helper.ts");

    let entry_path = root.join("hvigorfile.ts");
    std::fs::write(
        &entry_path,
        r#"
        import { appTasks } from '@ohos/hvigor-ohos-plugin';
        export async function loadDynamic() {
            const mod = await import('./hvigor/dyn-helper');
            return mod.DYNAMIC_VALUE;
        }
        export default { system: appTasks, plugins: [] };
        "#,
    )
    .expect("write hvigorfile.ts");

    let bundled = HvigorScriptBundler::new(&entry_path)
        .bundle()
        .await
        .expect("bundle with dynamic import must produce a single chunk");

    assert!(bundled.code.contains("lazy-loaded-ok"));
    let canon = arkdown_path::canonicalize_or_owned(&dyn_helper);
    assert!(bundled.bundled_files.contains(&canon));
    assert!(bundled.bundled_file_hashes.contains_key(&canon));
}
