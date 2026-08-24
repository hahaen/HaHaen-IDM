# HaHaen-IDM

HaHaen-IDM 是面向 Windows 11 的绿色便携式分流下载器。解压后直接运行即可，不要求管理员权限，也不会把任务记录写入注册表或系统目录。

## 当前版本

第一阶段已实现：

- HTTP / HTTPS 地址检查与服务器文件名识别
- 自动识别并发连接数的 HTTP Range 分段下载，支持手动指定 1～32 连接
- 不支持 Range 时自动降级为单连接并提示
- 暂停、继续、取消、重试、删除任务记录和打开保存目录
- 分段临时文件、断点续传和程序重启后的任务恢复
- 合并后文件大小校验，目标文件支持覆盖、自动重命名和取消
- 本地 JSON 任务持久化，数据保存在程序目录 `data` 下
- Windows 11 风格 React 界面，使用 HaHaen 吉祥物 Logo

## 开发环境

- Node.js 20+
- Rust stable
- Windows 11 WebView2
- pnpm（推荐）

```powershell
pnpm install
pnpm tauri dev
```

仅预览前端可以运行 `pnpm dev`，但真实下载、目录选择和打开文件功能需要 Tauri 容器。

## 构建与绿色版

```powershell
pnpm tauri build
pnpm package:portable
```

Tauri 构建产物位于 `src-tauri/target/release/bundle`。绿色版脚本会把 `HaHaen-IDM.exe`、Logo、README 和运行所需 WebView2 相关文件整理到 `portable/`，然后生成 ZIP。程序运行时会在 exe 同目录创建 `data/` 和 `data/temp/`。

## 数据与安全

任务 URL、文件名和本地路径只保存在本机的 `data/tasks.json`，不会上传到第三方服务。文件名会清理 Windows 非法字符并限制在用户选择的保存目录内；下载完成的文件不会被自动执行。删除任务记录或取消任务时不会删除正式下载文件。

## 已知限制

- 第一阶段校验使用服务器文件大小；MD5、SHA-1、SHA-256 校验将在后续版本加入。
- Windows 原生通知、系统代理、速度限制和开机启动配置预留了设置字段，下载核心的自动重试和通知策略仍会继续完善。
- 部分需要登录、签名过期或强制 Cookie 的地址无法直接下载，需要提供可用的直链。

自动连接策略会结合文件大小和服务器 Range 能力选择连接数：小文件减少连接，大文件逐步增加到 24 个；不支持 Range 的服务器自动使用单连接。
