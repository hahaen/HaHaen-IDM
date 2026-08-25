# HaHaen-IDM Agent 开发指南

## 项目概览

HaHaen-IDM 是面向 Windows 11 的绿色便携式分段下载器。项目使用 React + TypeScript + Vite 构建界面，使用 Tauri 2 和 Rust 承担桌面能力、网络请求、文件读写及下载任务管理。

当前项目的主要目标是：在不依赖管理员权限、不写入注册表的前提下，提供支持断点续传、HTTP Range 分段下载、暂停/继续和本地任务持久化的下载体验。

## 技术栈与运行环境

- Node.js 20 或更高版本
- pnpm（优先使用，不要混用 npm/yarn 修改依赖）
- React 18、TypeScript、Vite、Vitest
- Tauri 2、Rust stable、Tokio、Reqwest
- Windows 11 WebView2

安装依赖：

```powershell
pnpm install
```

## 目录职责

```text
src/                         React 前端、类型、样式和 Vitest 测试
src/App.tsx                  页面状态、任务列表、弹窗和前端辅助函数
src/types.ts                 前后端共享的数据结构定义
src/styles.css               Windows 11 风格界面样式
src-tauri/src/main.rs        Tauri 命令、下载引擎、持久化和 Windows 文件操作
src-tauri/tauri.conf.json    Tauri 窗口、安全策略和打包配置
scripts/package-portable.ps1 便携版目录和 ZIP 打包脚本
public/                      前端静态资源
portable/                    当前便携版输出目录，不作为核心源码修改位置
dist/                        Vite 构建输出
```

## 常用命令

```powershell
# 仅启动前端预览
pnpm dev

# 启动完整 Tauri 桌面应用
pnpm tauri:dev

# 类型检查并构建前端
pnpm build

# 运行前端单元测试
pnpm test

# 构建 Tauri 安装包
pnpm tauri:build

# 生成便携版目录和 ZIP
pnpm package:portable
```

修改下载流程、Tauri 命令或 Rust 依赖后，优先执行：

```powershell
pnpm test
pnpm build
cargo test --manifest-path src-tauri/Cargo.toml
```

如果本机没有可用的 Rust 工具链，应在结果中明确说明，不能把未执行的 Rust 测试描述为已通过。

## 架构约定

### 前端

- `src/App.tsx` 负责页面交互和任务展示；可复用的数据转换、格式化和进度计算函数应保持为纯函数，方便测试。
- `src/types.ts` 是任务、分段、设置和 URL 元数据的类型来源。新增字段时同步考虑 Rust 的 serde 结构和旧任务数据兼容性。
- 前端通过 Tauri `invoke` 调用 Rust 命令，不要在 React 层直接实现下载、合并文件或修改任务持久化文件。
- Rust 事件推送的任务数据进入前端后，应经过 `normalizeTask` 等兼容处理，再更新 React 状态。
- 可见文本、按钮标签、错误提示和注释使用简体中文；变量名、命令名和 Rust/TypeScript API 保持英文。

### Rust/Tauri

- `src-tauri/src/main.rs` 暂时集中承载后端逻辑。新增功能时优先复用已有的任务状态更新、持久化和事件通知流程；只有文件明显膨胀时再拆分模块。
- 对外暴露给前端的函数使用 `#[tauri::command]`，并同步加入 `tauri::generate_handler!`。
- 任务状态修改必须经过统一的状态更新和持久化流程，并通过任务事件通知前端，避免出现 UI、内存和 `tasks.json` 不一致。
- 下载分段使用临时目录中的 `segment_*.part` 文件，单连接下载使用 `single.part`。合并成功后再清理临时目录。
- 暂停、取消、重试和程序重启恢复必须保留已有临时文件进度，不能无条件从零开始下载。
- 文件名必须经过 Windows 非法字符清理；保存路径只能落在用户选择的目录中，禁止因为 URL 或响应头直接构造任意路径。
- 网络错误、文件系统错误和任务状态错误应转换为可读的中文错误信息，不要泄露不必要的内部路径或调试细节。

## 下载功能的关键不变量

- 分段范围必须连续、无重叠、无空洞，并覆盖完整文件区间。
- 服务器不支持 Range、文件大小未知或探测结果不可靠时，应安全降级为单连接模式。
- 分段续传时，临时文件实际长度是恢复进度的重要依据；记录中的进度不能超过分段期望长度。
- 合并前应确认所有分段完成，合并后应校验目标文件大小。
- 暂停和取消是可恢复的控制操作；删除任务记录不应误删正式下载文件。
- 下载完成的文件不能被程序自动执行。

## 数据与文件位置

程序运行时在 exe 所在目录使用本地 `data/`：

```text
data/tasks.json       任务记录和设置
data/temp/<task-id>/  下载中的临时分段文件
```

这些数据仅保存在本机。修改持久化结构时必须考虑旧版本 `tasks.json` 的读取兼容，推荐使用 serde 默认值或前端归一化逻辑，而不是直接假定所有字段都存在。

## 测试要求

- 修改 `src/App.tsx` 中的格式化、进度、归一化或任务合并逻辑时，必须同步更新 `src/App.test.ts`。
- 修改 Rust 的分段、文件名清理、自动连接数或恢复逻辑时，必须补充 `src-tauri/src/main.rs` 中的 Rust 单元测试，或说明为何无法覆盖。
- 至少覆盖：空值、边界值、未知文件大小、Range 不支持、暂停/取消、旧字段格式和异常任务数据。
- 不要在测试中访问真实下载站点；网络行为应通过纯函数、测试替身或本地可控服务验证。

## 变更流程

1. 先阅读相关前后端代码和类型定义，确认数据流与任务状态转换。
2. 进行最小范围修改，避免顺手重写无关 UI、格式化或编码问题。
3. 新增 Tauri 命令时同时更新调用方、类型、命令注册和测试。
4. 运行与改动匹配的测试、类型检查和构建。
5. 检查 `git diff`，确认没有把 `dist/`、临时下载文件、个人路径或大体积构建产物混入源码变更。

## 安全与兼容性

- 不要关闭或放宽 Tauri CSP 来绕过问题；新增外部资源时只添加必要来源。
- 不要把 URL、Cookie、Authorization 或本地任务路径发送到第三方服务。
- 不要使用 shell 拼接用户输入来打开文件或目录；优先使用 Rust 标准库和 Tauri 能力，并校验路径。
- 不要执行下载后的文件，也不要默认启用管理员权限。
- 修改依赖时更新 `package.json` 和 `pnpm-lock.yaml`，优先选择当前项目已使用的库。
- 保持 Windows 路径、UTF-8 文本、文件名清理和 WebView2 便携运行方式兼容。

## 交付前检查清单

- [ ] `pnpm test` 通过
- [ ] `pnpm build` 通过
- [ ] Rust 相关改动已运行 `cargo test --manifest-path src-tauri/Cargo.toml`
- [ ] Tauri 命令的前端调用、类型和注册表已同步
- [ ] 暂停、继续、取消、重试和重启恢复逻辑未被破坏
- [ ] 没有提交 `dist/`、临时文件、个人目录或不必要的 ZIP 构建产物
- [ ] `git diff` 与需求范围一致
