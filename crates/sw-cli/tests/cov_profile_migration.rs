//! 0.5.3 覆蓋補測（sw-cli 一）：profile 遷移（p290：只對管理目錄的 prpl template 補入 `timeout_recovery_keys`）。
//!
//! 經公開入口 `setup_cmd::materialize_assets` 驅動：每個案例寫一份 profile，逐位元組斷言遷移結果，
//! 或斷言拒絕遷移時的錯誤訊息與「原檔位元組不變」。

mod support;

use support::*;

fn dirs(t: &TestEnv) -> sw_cli::setup_cmd::UserDirs {
    let env = sw_proto::runtime_paths::EnvSnapshot::from_pairs(vec![]);
    sw_cli::setup_cmd::user_dirs(&env, &t.home())
}

/// 把 `input` 寫成 managed profiles 目錄裡的 `name`，跑一次 materialize_assets，回傳（結果，檔案位元組）。
fn run(name: &str, input: &[u8], force: bool) -> (Result<(), String>, Vec<u8>) {
    let t = TestEnv::posix().with_real_service();
    let d = dirs(&t);
    let profile = d.config.join("profiles").join(name);
    std::fs::create_dir_all(profile.parent().unwrap()).unwrap();
    std::fs::write(&profile, input).unwrap();
    let result = t
        .with_cli_ctx(|ctx| sw_cli::setup_cmd::materialize_assets(ctx, &d, force))
        .map(|_| ())
        .map_err(|e| format!("{e:?}"));
    (result, std::fs::read(&profile).unwrap())
}

fn migrated(input: &str, expected: &str) {
    let (result, after) = run("custom.yaml", input.as_bytes(), false);
    assert!(result.is_ok(), "遷移應成功：{result:?}\n輸入：{input:?}");
    assert_eq!(String::from_utf8(after).unwrap(), expected, "輸入：{input:?}");
    sw_proto::yaml11::safe_load(expected).expect("遷移結果必須仍是合法 YAML");
}

fn refused(input: &str, message: &str) {
    let (result, after) = run("custom.yaml", input.as_bytes(), false);
    let err = result.expect_err(&format!("應拒絕遷移：{input:?}"));
    assert!(err.contains(message), "錯誤應含「{message}」，實得：{err}\n輸入：{input:?}");
    assert!(err.contains("profile 遷移失敗"), "{err}");
    assert_eq!(after, input.as_bytes(), "拒絕時原檔必須逐位元組不變");
}

const KEY: &str = "timeout_recovery_keys: [CTRL_C]";

#[test]
fn migration_appends_newline_before_key_when_file_has_no_trailing_newline() {
    migrated(
        "profiles:\n  b:\n    platform: prpl",
        &format!("profiles:\n  b:\n    platform: prpl\n    {KEY}"),
    );
}

#[test]
fn migration_reads_list_form_names_from_name_or_profile_name_and_skips_nameless_rows() {
    migrated(
        "profiles:\n  - plain-string\n  - profile_name: by-profile-name\n    platform: prpl\n  - platform: prpl\n    prompt_regex: x\n  - name: by-name\n    platform: prpl\n",
        &format!(
            "profiles:\n  - plain-string\n  - profile_name: by-profile-name\n    platform: prpl\n    {KEY}\n  - platform: prpl\n    prompt_regex: x\n  - name: by-name\n    platform: prpl\n    {KEY}\n"
        ),
    );
}

#[test]
fn migration_skips_non_mapping_and_blank_named_templates_in_mapping_form() {
    migrated(
        "profiles:\n  scalar: 5\n  ' ':\n    platform: prpl\n  real:\n    platform: prpl\n",
        &format!("profiles:\n  scalar: 5\n  ' ':\n    platform: prpl\n  real:\n    platform: prpl\n    {KEY}\n"),
    );
}

#[test]
fn migration_of_top_level_template_without_targets_appends_at_end_of_file() {
    migrated("# header\nplatform: prpl\nprompt_regex: x\n", &format!("# header\nplatform: prpl\nprompt_regex: x\n{KEY}\n"));
}

#[test]
fn migration_ignores_non_prpl_and_already_migrated_templates() {
    for input in [
        "profiles:\n  s:\n    platform: shell\n",
        "profiles:\n  p:\n    platform: prpl\n    timeout_recovery_keys: []\n",
        "just: a scalar mapping\n",
    ] {
        let (result, after) = run("custom.yaml", input.as_bytes(), false);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(after, input.as_bytes(), "不需遷移的檔案不得被改寫：{input:?}");
    }
}

#[test]
fn migration_leaves_unparsable_non_profile_documents_alone_but_refuses_profile_like_ones() {
    let (result, after) = run("custom.yaml", b"not: [valid\n", false);
    assert!(result.is_ok(), "與 profile 無關的壞 YAML 不歸遷移管：{result:?}");
    assert_eq!(after, b"not: [valid\n");
    for marker in ["profiles:", "platform:", "profile_name:"] {
        let input = format!("{marker} x\nbroken: [\n");
        refused(&input, "YAML 無法解析");
    }
}

#[test]
fn migration_refuses_files_that_are_not_utf8() {
    let (result, after) = run("custom.yaml", b"profiles:\n  b:\n    platform: prpl\n\xff\n", false);
    assert!(result.expect_err("非 UTF-8 必須拒絕").contains("profile 不是 UTF-8"));
    assert_eq!(after, b"profiles:\n  b:\n    platform: prpl\n\xff\n");
}

#[test]
fn migration_refuses_when_template_cannot_be_located_safely() {
    refused("profiles:\n  b: {platform: prpl}\n", "template b 使用 flow mapping 或 alias，拒絕改寫");
    refused("profiles: {b: {platform: prpl}}\n", "flow-style 或 alias profiles 無法安全插入");
    refused(
        "profiles:\n  b:\n    platform: prpl\n  b:\n    platform: prpl\n",
        "template b 重複，拒絕不確定遷移",
    );
    refused("{profiles: {b: {platform: prpl}}}\n", "找不到 profiles mapping");
    refused("profiles:\n\tb:\n    platform: prpl\n", "YAML");
    refused(
        "profiles:\n  ? b\n  : platform: prpl\n",
        "找不到 template b 的原始位置",
    );
}

#[test]
fn migration_refuses_unsafe_list_templates() {
    refused("profiles: [{name: b, platform: prpl}]\n", "flow-style 或 alias profiles 無法安全插入");
    refused(
        "profiles:\n  - {name: b, platform: prpl}\n",
        "profiles list 第 0 個 template 使用 flow mapping 或 alias，拒絕改寫",
    );
}

#[test]
fn migration_handles_quoted_and_nested_keys_when_locating_templates() {
    // 含冒號的引號 key、flow 括號裡的冒號與跳脫字元不得被當成 mapping 分隔符。
    migrated(
        "profiles:\n  \"q:uoted\": \n    platform: prpl\n",
        &format!("profiles:\n  \"q:uoted\": \n    platform: prpl\n    {KEY}\n"),
    );
    migrated(
        "profiles:\n  'it''s':\n    platform: prpl\n",
        &format!("profiles:\n  'it''s':\n    platform: prpl\n    {KEY}\n"),
    );
    migrated(
        "profiles:\n  \"a\\\"b\":\n    platform: prpl\n",
        &format!("profiles:\n  \"a\\\"b\":\n    platform: prpl\n    {KEY}\n"),
    );
}

#[test]
fn force_keeps_existing_default_profile_that_already_has_the_key_in_any_nesting_level() {
    // --force 取代 asset 之前：YAML 任一層（含序列內）已有該鍵就保留原檔。
    let kept = "profiles:\n  - name: a\n    platform: shell\n    nested:\n      - timeout_recovery_keys: []\n";
    let (result, after) = run("default.yaml", kept.as_bytes(), true);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(after, kept.as_bytes());
}

#[test]
fn force_replaces_unparsable_non_profile_default_with_the_shipped_asset() {
    let (result, after) = run("default.yaml", b"junk: [unterminated\n", true);
    assert!(result.is_ok(), "{result:?}");
    let asset = sw_cli::assets::PROFILE_ASSETS.iter().find(|a| a.rel == "profiles/default.yaml").unwrap();
    assert_eq!(after, asset.bytes, "沒有 profile 特徵的壞檔視為可取代");
}

#[test]
fn force_refuses_unparsable_profile_like_default_and_keeps_it() {
    let input = b"profiles:\n  b:\n    broken: [\n";
    let (result, after) = run("default.yaml", input, true);
    let err = result.expect_err("無法安全檢查的 profile 不得被 force 取代");
    assert!(err.contains("檢查既有 profile") && err.contains("YAML 無法解析"), "{err}");
    assert_eq!(after, input);
}

#[test]
fn migration_refuses_templates_it_cannot_locate_unambiguously_in_the_text() {
    // block scalar 內容裡的 tab：YAML 合法，但無法精確定位 template，拒絕改寫。
    refused(
        "profiles:\n  b:\n    platform: prpl\n    note: |\n      \tcontent with tab\n",
        "YAML 使用 tab 縮排，無法精確定位 template",
    );
    // 頂層出現兩次 profiles：解析結果只保留一份，但文字上有兩個位置，拒絕不確定的遷移。
    refused(
        "profiles:\n  a:\n    platform: prpl\nprofiles:\n  b:\n    platform: prpl\n",
        "profiles mapping 重複，拒絕不確定遷移",
    );
}

#[test]
fn migration_handles_list_items_whose_mapping_starts_on_the_next_line() {
    // "-" 單獨一行、欄位在下一行縮排：欄位縮排取自下一行，補入的鍵與其他欄位對齊。
    migrated(
        "profiles:\n  -\n    name: b\n    platform: prpl\n",
        &format!("profiles:\n  -\n    name: b\n    platform: prpl\n    {KEY}\n"),
    );
}

#[test]
fn migration_of_top_level_template_skips_document_markers_and_refuses_flow_style_roots() {
    // 文件起始標記不是 mapping 鍵，不得被當成最後一個頂層鍵。
    migrated("---\nplatform: prpl\nprompt_regex: x\n", &format!("---\nplatform: prpl\nprompt_regex: x\n{KEY}\n"));
    // 整份是 flow mapping：沒有可定位的頂層鍵，拒絕而不是亂插。
    refused("{platform: prpl, prompt_regex: x}\n", "頂層 template 沒有可定位的 mapping");
}

#[test]
fn migration_skips_unindented_sequence_lines_when_scanning_for_profiles_key() {
    // 第 0 欄的 `- name: x` 帶冒號，解析片段 `- name: null` 為 YAML 序列而非 mapping，map_key 必須略過並繼續定位 profiles。
    migrated(
        "other:\n- name: x\nprofiles:\n  p:\n    platform: prpl\n",
        &format!("other:\n- name: x\nprofiles:\n  p:\n    platform: prpl\n    {KEY}\n"),
    );
}

#[test]
fn migration_refuses_when_post_validation_sees_a_shadowing_non_string_key() {
    // 顯式整數鍵 `? 1` 排在字串鍵 `'1'` 之前：文字定位器插進 `'1'`，驗證端按 py_str_of 找到先出現的整數鍵 `1`（shell template），
    // 因而攔截並拒絕改寫，原檔保持不變。
    refused(
        "profiles:\n  ? 1\n  : {platform: shell}\n  '1':\n    platform: prpl\n",
        "遷移結果 template 1 的 timeout_recovery_keys 不符",
    );
}
