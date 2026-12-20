//! 改盘符写路径的纯校验分支测试：不修改任何系统状态，任何权限下都能跑。

use usbcore::engine::LetterAssignResult;
use usbcore::LetterAssigner;
use usbwin::WindowsLetterAssigner;

const ZERO_GUID: &str = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\";

fn assert_fail(result: LetterAssignResult, expected: &str) {
    assert!(!result.success, "预期失败，实际成功: {}", result.message);
    assert_eq!(result.message, expected);
}

#[test]
fn invalid_target_letter_is_rejected_before_anything_else() {
    let mut assigner = WindowsLetterAssigner::new();

    // 校验顺序与 C# 一致：字母非法最先判断，空卷标识/空盘符都排在后面。
    let expected = "目标盘符 C: 不合法：只允许 D–Z（A/B 为软驱保留，C 为系统盘）。";
    assert_fail(assigner.assign_volume("", 'C'), expected);
    assert_fail(assigner.assign('c', None), expected);
    assert_fail(assigner.assign_volume("x", 'B'), "目标盘符 B: 不合法：只允许 D–Z（A/B 为软驱保留，C 为系统盘）。");
    assert_fail(assigner.assign_volume("x", '1'), "目标盘符 1: 不合法：只允许 D–Z（A/B 为软驱保留，C 为系统盘）。");
}

#[test]
fn assign_requires_current_letter_and_rejects_same_letter() {
    let mut assigner = WindowsLetterAssigner::new();

    assert_fail(
        assigner.assign('Y', None),
        "该卷当前没有盘符，无法按盘符定位；请改用卷标识分配。",
    );
    // target 会先转大写，再与 current 比较。
    assert_fail(assigner.assign('y', Some('Y')), "卷已经在 Y: 上，无需改派。");
    assert_fail(assigner.assign('Y', Some('y')), "卷已经在 Y: 上，无需改派。");
}

#[test]
fn assign_missing_current_letter_reports_not_found() {
    let mut assigner = WindowsLetterAssigner::new();

    // Q 在基线机上是空闲盘符；若机器上恰好有 Q:，这个用例会误报，换一个必然空闲的字母不现实，
    // 所以这里只在 Q 不存在时断言文案，否则直接跳过。
    if usbwin::volume::logical_drive_exists('Q') {
        return;
    }
    assert_fail(
        assigner.assign('Y', Some('Q')),
        "找不到盘符 Q: 对应的卷。",
    );
}

#[test]
fn blank_or_unknown_volume_id_reports_not_found() {
    let mut assigner = WindowsLetterAssigner::new();

    assert_fail(assigner.assign_volume("", 'Y'), "卷标识为空，无法分配盘符。");
    assert_fail(assigner.assign_volume("   ", 'Y'), "卷标识为空，无法分配盘符。");
    assert_fail(
        assigner.assign_volume(ZERO_GUID, 'Y'),
        &format!("找不到卷：{ZERO_GUID}"),
    );

    assert_fail(assigner.remove_volume(""), "卷标识为空，无法移除盘符。");
    assert_fail(
        assigner.remove_volume(ZERO_GUID),
        &format!("找不到卷：{ZERO_GUID}"),
    );
}

#[test]
fn gate_falls_back_to_one_of_the_two_names() {
    let assigner = WindowsLetterAssigner::new();
    let name = assigner.gate_name();
    assert!(
        name == usbwin::assign::GLOBAL_GATE_NAME || name == usbwin::assign::LOCAL_GATE_NAME,
        "gate_name={name:?}"
    );
}
