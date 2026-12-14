<!--
1. 外部贡献与日常开发 PR 请统一提向 `dev` 分支（`main` 仅接受发版/同步）。
2. PR 标题格式：`<type>[(scope)]: <中文简明摘要>`（如 `fix(stitch): 修复滚动长截图拼接残影`）。
3. AI 辅助生成的 PR 请先以 Draft 发起，经本人核验并跑通测试后再转为 Ready。
-->

## 变更说明

- 关联 Issue：（如 `Fixes #123`，无则留空）
- 改动内容：
  - 

## 验证结果

- [ ] `cargo fmt --all -- --check` 通过
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` 通过
- [ ] `cargo test --workspace` 通过
- [ ] 已完成 Windows 真机实测（Bug 修复请简述复现 → 修复验证；涉及 UI 请附截图或 GIF）

<!-- 如存在未运行的检查、新增依赖/体积变化或 config.toml 兼容性影响，请补充说明： -->

## 确认事项

- [ ] 遵守 crate 分层边界，未引入重型依赖，未提交密钥、隐私或临时构建产物
