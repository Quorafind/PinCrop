<h1 align="center">PinCrop</h1>

<p align="center">
  <strong>基于 Rust 与 <a href="https://github.com/DEEIX-AI/cpui">CPUI</a> 构建的极简 Windows 全局画中画（PiP）浮窗工作台</strong><br />
  单文件 <strong>~3.5 MB</strong> · 零 Electron / 零运行时依赖 · GPU 显存零拷贝 · 专为观测 AI 输出与多任务并行盯盘而生
</p>

<p align="center">
  <img alt="Platform" src="https://img.shields.io/badge/platform-Windows%2010%2F11%20(1903%2B)-0078D4?style=flat-square" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-Edition%202024-DEA584?style=flat-square" />
  <img alt="UI" src="https://img.shields.io/badge/Dashboard-CPUI%20Pure%20CPU-22C55E?style=flat-square" />
  <img alt="License" src="https://img.shields.io/badge/license-MIT-3B82F6?style=flat-square" />
  <a href="https://linux.do/"><img alt="LINUX DO" src="https://img.shields.io/badge/Community-LINUX%20DO-1E293B?style=flat-square" /></a>
</p>

![PinCrop 观测 AI 输出画中画实战场景](docs/images/showcase-ai-pip.png)

> 在写代码、看文档或开会的同时，将 **Claude Code / Codex CLI 终端输出**、**Web AI 流式对话局部区域**、**CI 流水线** 或任意桌面窗口钉在屏幕一角——**不切窗口、不打断心流**，需要干预时**双击浮窗原地滚动、划选复制或直接输入中文指令**。

---

## 为什么做 PinCrop？

在高频使用 AI Coding Agent（Claude Code、Codex CLI、Cursor、Web Chat 等）并行开发时，你经常需要同时盯着两三个后台终端或网页的流式输出，等待它跑完测试、给出 Diff 或请求确认。反复 `Alt + Tab` 切窗既打断思路，又占满屏幕。

在设计 PinCrop 之前，我们调研并致敬了 Windows 与 macOS 生态中多位优秀的先驱：

- **[OnTopReplica](https://github.com/LorenzCK/OnTopReplica)**（Windows 早期经典）：最早普及 Windows 实时局部窗口置顶复制的开源工具；但基于传统缩略图机制，**不支持 Windows Terminal 后台标签/最小化时的流式矢量终端截取**，也缺少终端回滚历史与原地输入体验。
- **[Microsoft PowerToys — Crop And Lock](https://learn.microsoft.com/en-us/windows/powertoys/crop-and-lock)**（微软官方工具）：内置在 PowerToys 中的快捷窗口裁剪置顶小工具；但受限于其裁剪与 Reparent 机制，**对单个源窗口往往只能单次截屏裁剪，无法针对同一个窗口同时多次框选多个不同局部区域并发盯盘**，也不支持后台终端流式输出与网页后台标签持续刷新。
- **[iFloat](https://ifloat.app)** 与 **[FloPiP](https://github.com/HelloWorldImJoe/FloPiP)**（macOS 现代画中画代表）：在多浮窗工作台、局部框选与轻量化交互体验上给予了重要启发。

**PinCrop** 融合上述先驱的优秀思路，以纯 **Rust + Win32/DirectX** 与 **[CPUI](https://github.com/DEEIX-AI/cpui)** 原生重塑 Windows 全局画中画体验：

- **极致轻量化**：管理工作台采用纯 CPU 渲染框架 **[CPUI](https://github.com/DEEIX-AI/cpui)**（空闲 **0% GPU 占用**、极低内存），无 Electron、无 WebView2，发布单文件 `pincrop.exe` 仅 **~3.5 MB**。
- **同窗多次自由裁剪 & 多路并发**：对任意桌面窗口可**不限次数同时创建多个独立浮窗、分别框选不同局部区域**，所有浮窗共享同一 GPU 设备零拷贝渲染，互不抢占。
- **突破后台限制的终端流式观测**：原生无侵入读取 Windows Terminal / 独立控制台字符缓冲区，**哪怕目标标签页藏在后台未选中、被完全遮挡甚至整个 Terminal 最小化**，依然毫秒级 16 色矢量清晰渲染，支持 2000 行回滚历史、底部跟随局部裁剪、划选复制与不切窗直接输入中英文。
- **网页标签页后台局部投送**：配套轻量 Chrome MV3 扩展，在工作台直接列出最近活跃标签页；框选任意网页区域或单个 DOM 元素后，**主浏览器切走标签页依然后台持续刷新**，双击浮窗可原地滚动与交互。

---

## 界面与用例展示

### 1. CPUI 极简桌面工作台 · 新建捕获与实时预览
启动即展示暖纸浅色一体化管理面板（关窗自动缩回系统托盘，重复启动自动唤出主窗口），顶部集成 `Ctrl + K` 全局搜索与 Chrome 扩展状态胶囊，异步采样全部运行中窗口缩略图并实时预览每个 Windows Terminal 会话输出，点击缩略图即可创建浮窗：

![PinCrop 新建捕获工作台](docs/images/dashboard-capture.png)

### 2. Chrome 网页扩展 · 最近活跃标签页与后台局部刷新
连接内置 Chrome 扩展后，工作台直接同步最近活跃标签页（按「投送中 → 当前页 → 最近访问」排序），一键跳转框选任意网页局部区域或锁定单个 DOM 元素并持续后台刷新：

![PinCrop 网页标签与扩展面板](docs/images/dashboard-web-tabs.png)

### 3. 多浮窗集中管控与工作区恢复
在「活跃浮窗」页一目了然掌控全部终端、网页与窗口浮窗，一键切换交互、暂停、点击穿透、阴影、光标显示与重置裁剪；支持收藏单窗预设或保存整套 **Workspace 工作区**，重启后自动重新匹配目标恢复布局：

![PinCrop 活跃浮窗集中管控](docs/images/dashboard-active.png)

---

## 核心特性一览

| 能力模块 | 核心亮点 |
| --- | --- |
| **CPUI 暖纸管理工作台** | 基于 [CPUI](https://github.com/DEEIX-AI/cpui) 纯 CPU 渲染，暖纸浅色一体化 Win32 标题栏集成 `Ctrl + K` 全局搜索与 Chrome 扩展状态胶囊；「新建捕获」统一 16:10 卡片网格，「活跃浮窗」表格支持实时裁剪预览、单窗定位与隐藏，「工作区与收藏」自带 16:8 真实屏幕布局缩略示意图，760×640 双栏设置弹窗集成快捷键录制、浮窗手势、检测更新与关于信息 |
| **AI / Terminal 专属跟踪** | 枚举全部 Windows Terminal 标签页/分屏与独立控制台；**后台/最小化持续流式矢量刷新**；支持行列网格吸附局部裁剪（底部自动跟随最新输出）、2000 行增量回滚历史、字符级划选复制、`Ctrl + 单击` 打开链接、原生中文 IME 跟随光标原地输入（自动适配普通控制台与 Claude Code / TUI VT Raw 模式） |
| **Chrome 网页后台局部投送** | 配套 Manifest V3 扩展（`chrome-extension/`），本机回环 `127.0.0.1:43827` 通信；支持 `Alt + Shift + P` 自由框选局部区域或 `Shift + 单击` 锁定 DOM 元素自动追踪；**切走标签页后台持续刷新**；双击浮窗不切标签即可滚动、点击、划选复制与输入中文 |
| **WGC 零拷贝多窗画中画** | 支持**同一源窗口多次不同局部裁剪并发悬浮**、按程序创建（默认「跟随程序活跃窗口」热切换）或 `Ctrl + Alt + N` 多屏拾取器框选屏幕/窗口相对区域；DirectComposition 硬件预乘 Alpha 圆角、双层柔和阴影、八方向缩放悬停边角发亮；小选区按 1:1 原尺寸呈现并可自由缩小；**源窗口最小化后浮窗继续实时播放**（「设置 → 常规」可关） |
| **反向键鼠双模交互** | 双击普通浮窗即可原地操作源窗口（经 DPI 与裁剪区精确逆映射）；自动按窗口类名识别 Electron / Chromium / WebView2 / WinUI 等现代程序；最小化停放状态下支持**隐身瞬时交互**（不弹原窗口挡屏）；提供 **后台静默（`PostMessageW`）** 与 **前台兼容（`SendInput`）** 双模式自由切换 |
| **工作区与防打扰设计** | 默认置顶且不抢夺焦点（`WS_EX_NOACTIVATE`）、支持跨虚拟桌面、点击穿透 + `Ctrl + Alt + T` 一键逃生恢复；默认在远控/录屏中完整可见，并可在「设置 → 常规」按需实时开启 `WDA_EXCLUDEFROMCAPTURE` 防截屏隐私保护 |

---

## 技术架构

PinCrop 采用 **「主线程纯 CPU 工作台 + 专用 STA 核心采集渲染线程」** 双线程解耦架构，除 `cpui` 与官方 `windows` / `windows-numerics` bindings 外**零重型第三方依赖**（连 Chrome 扩展所需的 RFC 6455 WebSocket 服务端均由纯 Rust `std` 实现）。

```mermaid
flowchart TB
    subgraph MainThread["主线程 · 桌面管理工作台（CPUI 纯 CPU 渲染）"]
        UI["DashboardApp (src/dashboard/ui.rs)\n一体化暖纸浅色 Win32 标题栏 · Ctrl+K 全局搜索 · 3 页工作台与双栏设置弹窗"]
    end

    Bridge["DashboardBridge (src/dashboard/bridge.rs)\nMutex<DashboardSnapshot> + VecDeque<UiCommand> + Waker / WM_APP"]
    UI <--> Bridge

    subgraph CoreThread["核心 STA 线程 · Win32 消息循环与多源调度 (src/app.rs)"]
        Tray["托盘 & 全局快捷键 & 屏幕拾取器\n(tray.rs / hotkey.rs / picker_overlay.rs)"]
        Store["Workspace & 收藏持久化\n(%APPDATA%\\PinCrop\\workspaces.json)"]
        Input["反向键鼠交互引擎 (src/input/mod.rs)\n后台静默 PostMessageW / 前台兼容 SendInput"]

        subgraph Pipe1["管线 A · 桌面窗口 / 屏幕画中画（支持同窗多裁剪）"]
            WGC["WGC Free-Threaded 帧池\n(src/capture/wgc.rs)\nID3D11Texture2D 显存零拷贝"]
            FW["FloatWindow\n(float_window.rs)"]
            WGC --> FW
        end

        subgraph Pipe2["管线 B · Windows Terminal 流式矢量跟踪"]
            Poller["后台轮询器 (src/terminal/mod.rs)\nAttachConsole + ReadConsoleOutputW\n增量回滚历史 (buffer.rs)"]
            TW["TerminalWindow\n(terminal_window.rs)\nDirect2D + DirectWrite 16色矢量渲染"]
            Poller --> TW
        end

        subgraph Pipe3["管线 C · Chrome 网页局部后台投送"]
            Ext["Chrome MV3 扩展 (chrome-extension/)\noffscreen tabCapture + DOM 选择器"]
            WS["纯 std RFC 6455 WebSocket\n(src/chrome/mod.rs · 127.0.0.1:43827)"]
            CT["ChromeTabCapture (chrome_tab.rs)\nPCFR RGBA 帧上传 GPU 纹理"]
            Ext <-->|"PCFR 二进制帧 / JSON 交互回传"| WS
            WS --> CT --> FW
        end

        subgraph GPU["共享 GPU 渲染与合成层 (src/graphics/)"]
            Dev["GraphicsDevice (device.rs)\nD3D11 + DXGI + DComp + D2D + DWrite"]
            Ren["FloatRenderer (renderer.rs + shader.hlsl)\nUV 裁剪 · 抗锯齿圆角 · 双层阴影 · 5键胶囊 HUD"]
            DComp["DirectComposition + Flip-Sequential SwapChain\nWS_EX_NOREDIRECTIONBITMAP · 可选 WDA_EXCLUDEFROMCAPTURE"]
            FW --> Ren
            TW --> Ren
            Dev --> Ren --> DComp
        end
    end

    Bridge <--> CoreThread
```

### 核心设计要点

1. **为什么工作台用 CPUI，浮窗用 D3D11 + DirectComposition？**
   - 管理面板属于低频操作界面，使用 **[CPUI](https://github.com/DEEIX-AI/cpui)** 纯 CPU 渲染可以在驻留后台与打开工作台时保持 **零 GPU 显存占用与极速冷启动**，避免引入几十 MB 的 WebView/Electron 运行时；
   - 而多路高频画中画浮窗需要 60fps+ 零拷贝实时视频合成、预乘 Alpha 圆角与柔和阴影，因此所有浮窗共享同一个多线程保护的 `GraphicsDevice`（D3D11 + DirectComposition + Direct2D/DirectWrite），每一路 WGC 捕获帧直接以 `ID3D11Texture2D` / `SRV` 留在显存中，经单次全屏三角形 HLSL Pixel Shader 完成 UV 局部裁剪、SDF 圆角抗锯齿、双层阴影衰减和缩放边角高亮后直接 `Present` 到 DirectComposition Visual——也正因为基于非破坏性的只读 WGC 帧池，**同一个源窗口可以任意次创建多个不同局部裁剪浮窗并排展示**。
2. **终端如何突破“后台标签页不渲染”的限制？**
   - Windows Terminal 切到后台标签或最小化后，DWM/WGC 无法采集非活跃标签画面。PinCrop 在 `src/terminal/` 中通过进程树发现 WT/ConPTY 会话，在全局串行锁保护下短暂 `AttachConsole` + `ReadConsoleOutputW` 读取原生字符与属性网格，通过帧间行重叠比对自动拼出最高 2000 行的增量回滚历史（`buffer.rs`），再交由 `TerminalWindow` 用 DirectWrite 矢量渲染——清晰度不受缩放影响，且交互态下通过 `WriteConsoleInputW` 直接注入文本/VT 序列，无需把原终端切到前台。
3. **Chrome 扩展桥接的零依赖安全设计**
   - `src/chrome/mod.rs` 使用纯 Rust `std::net::TcpListener` 手写完整的 RFC 6455 WebSocket 握手与分帧，仅绑定本机回环 `127.0.0.1:43827` 并严格校验 `Origin: chrome-extension://`，防止任意网页跨站连接；扩展侧在 `offscreen.js` 中使用 `tabCapture` 截取目标标签页局部或整页帧，以自定义魔数 `PCFR` 二进制帧高速推送至 PinCrop 上传 D3D11 纹理，并在交互态将滚轮/点击/划选/中文输入回传至原标签页 DOM。
4. **防重入与防递归细节**
   - 默认采用 `WDA_NONE` 确保远控/串流/录屏下完整看到浮窗与拾取器，同时可在「设置 → 常规」一键开关 `WDA_EXCLUDEFROMCAPTURE`（即时作用于全部浮窗），满足投屏隐私保护或整屏防套娃需求；
   - `SendInput` 注入的键鼠事件携带哨兵标记 `PINCROP_INJECT_TAG`，并短时穿透浮窗再还原光标，避免重叠场景下的输入自触发死循环。

### 源码目录结构

```text
PinCrop/
├── src/
│   ├── main.rs                  # 入口：Per-Monitor V2 DPI、单实例互斥锁、主/核心双线程启动
│   ├── app.rs                   # STA 核心调度器：浮窗生命周期、托盘/面板命令路由、跟随程序热切换
│   ├── math.rs                  # 裁剪 UV、双轴联动比例钳制、DPI/SendInput 坐标逆映射（含单测）
│   ├── workspace.rs             # 收藏预设与 Workspace 持久化、终端动态标题前缀归一化匹配
│   ├── capture/
│   │   ├── wgc.rs               # Windows.Graphics.Capture 自由线程零拷贝采集管线
│   │   └── chrome_tab.rs        # Chrome 扩展 RGBA 帧到 D3D11 SRV 纹理上传器
│   ├── chrome/mod.rs            # 纯 std RFC 6455 本地 WebSocket 服务与标签页状态同步
│   ├── dashboard/
│   │   ├── bridge.rs            # CPUI 主线程与核心 STA 线程双向快照/命令桥接
│   │   └── ui.rs                # 基于 CPUI 的暖纸浅色极简工作台与自定义 Win32 一体化标题栏
│   ├── graphics/
│   │   ├── device.rs            # 共享 D3D11 / DXGI / WinRT D3D / DComp / D2D / DWrite 上下文
│   │   ├── renderer.rs          # 单浮窗渲染器：HLSL 管线 + Direct2D 5 键悬浮胶囊 HUD
│   │   └── shader.hlsl          # 全屏三角形 UV 裁剪、SDF 圆角抗锯齿、双层柔和阴影着色器
│   ├── input/mod.rs             # 反向键鼠交互转发引擎（后台 PostMessageW / 前台 SendInput）
│   ├── terminal/
│   │   ├── mod.rs               # Windows Terminal / 控制台发现、后台缓冲轮询与输入注入
│   │   └── buffer.rs            # CJK 全角列对齐、16 色合并、2000 行增量回滚与划选模型
│   └── window/
│       ├── float_window.rs      # WGC / Chrome 通用浮窗 Win32 窗口、手势缩放与交互转发
│       ├── terminal_window.rs   # 终端专属矢量浮窗、滚轮历史、划选复制与中文 IME 锚定
│       ├── picker_overlay.rs    # 多屏硬件加速拾取器遮罩
│       ├── tray.rs              # 系统托盘图标与完整右键快捷菜单
│       ├── hotkey.rs            # 全局热键注册与持久化配置
│       ├── virtual_desktop.rs   # 跨虚拟桌面钉选辅助
│       ├── window_list.rs       # 顶层窗口枚举与按程序分组
│       └── window_thumb.rs      # 异步 16:9 窗口实时缩略图采样器
├── chrome-extension/            # Chrome Manifest V3 网页局部后台投送扩展（免编译即装）
├── docs/images/                 # README 用例展示截图
└── Cargo.toml
```

---

## 快速上手（开箱即用）

### 方式一：直接下载 Release 绿色包（推荐）

1. 前往本仓库 **[Releases 页面](https://github.com/Quorafind/PinCrop/releases/latest)** 下载最新压缩包：`PinCrop-v0.4.3-windows-x64.zip`。
2. 解压至任意文件夹，直接双击 **`pincrop.exe`** 即可运行（无需安装任何运行库，支持 Windows 10 1903+ / Windows 11 x64）。
3. **（可选）启用 Chrome 网页后台局部投送**：
   - 点击 PinCrop 顶部标题栏右上角的 **「Chrome 扩展」状态胶囊**（或托盘菜单 →「打开 Chrome 扩展目录」），自动定位压缩包自带的 `chrome-extension/` 文件夹（也可在 Release 页面按需单独下载 `PinCrop-chrome-extension-v0.4.3.zip`）；
   - 在 Chrome / Edge 地址栏打开 `chrome://extensions`，右上角开启 **「开发者模式」** → 点击 **「加载已解压的扩展程序」** → 选择该 `chrome-extension` 文件夹即可自动连上 PinCrop（标题栏地球图标亮起翠绿）。

### 方式二：从源码编译

环境要求：Windows 10/11 + Rust 工具链（`edition = "2024"`，推荐 Rust 1.85+，MSVC 目标）。

```powershell
# 调试构建并启动
cargo run

# 启动时直接唤起屏幕拾取器
cargo run -- --pick

# 运行单元测试
cargo test

# 单文件体积优化构建（LTO + strip，产物约 3.5 MB）
cargo build --release
```

---

## 快捷键与手势速查

### 全局快捷键（可在工作台右上角「设置 → 快捷键与手势」点击录制修改）

| 默认快捷键 | 功能 |
| --- | --- |
| `Ctrl + Alt + N` | 打开多屏拾取器，单击捕获窗口或拖拽框选局部区域 |
| `Ctrl + Alt + C` | **聚焦程序智能裁剪**：自动识别当前前台程序并切换最适配方案（终端直接弹出矢量浮窗并进入网格裁剪 / 已连扩展的浏览器直接唤起网页局部框选 / 其他程序锁定当前窗口直接拖拽裁局部） |
| `Ctrl + Alt + H` | 一键隐藏 / 恢复显示全部浮窗 |
| `Ctrl + Alt + T` | 点击穿透逃生：一键解除全部穿透浮窗（再按一次恢复） |
| `Alt + Shift + P`（Chrome 内） | 框选当前网页局部区域（按住 `Shift` 单击锁定单个 DOM 元素）并投送到 PinCrop |

### 浮窗手势

- **双击浮窗**：进入 / 退出交互模式（亮起翠绿边框；终端浮窗支持滚轮翻历史、划选复制与中文输入，普通/网页浮窗支持反向键鼠操作）
- **左键拖拽**：移动浮窗（交互态按住 `Alt + 拖拽` 或拖顶部标题/胶囊栏移窗）
- **四角 / 边缘拖拽**：悬停自动高亮发亮；普通/网页浮窗默认等比缩放（按住 `Shift` 自由比例）；终端浮窗**拖四角等比缩放文字与窗口**，**拖四边或按住 `Shift` 拖角**自由调整可视行列
- **滚轮**：观察态等比缩放浮窗（终端同步缩放字号）；交互态下转发滚轮或翻看终端历史（终端 `Shift + 滚轮` 整体等比缩放，`Alt + 滚轮` 独立调节字号）
- **`Ctrl + 滚轮`**：平滑调节不透明度（`20% ~ 100%`）
- **左键单击系统托盘图标**：一键唤出 / 收起 CPUI 桌面工作台；**右键单击托盘或浮窗**：打开完整菜单

---

## 已知边界说明

- **源窗口最小化后继续播放**：最小化的源窗口会被改为完全透明、可点穿的还原状态以保持出帧；双击浮窗进入交互态时支持原地隐身瞬时交互，不弹回源窗口挡屏（从任务栏 / Alt+Tab 切回即正常恢复，关闭浮窗后自动重新最小化）。Chrome / Edge / Electron 类程序被其他窗口完全遮挡时会自行停止绘制，网页场景建议使用 Chrome 扩展投送；以管理员权限运行或逐像素分层的窗口不做处理。
- **高权限 / 远控类窗口输入**：部分采用底层 Raw Input / 全局键盘钩子或以管理员权限运行的远程桌面客户端（受 Windows UIPI 与前后台焦点策略限制）无法在纯后台接收常规 Win32 键盘消息；对于此类窗口，PinCrop 默认保持**纯后台静默画中画观察（不弹窗抢屏、不闪烁）**，或建议搭配本地 Windows Terminal `ssh` + PinCrop 终端跟踪模式获得 100% 无损后台交互体验。

## 社区与致谢

- **[LINUX DO](https://linux.do/)** — 本项目在 [LINUX DO](https://linux.do/) 社区开源分享，欢迎前往交流反馈、提出建议与分享使用体验。
- **[CPUI](https://github.com/DEEIX-AI/cpui)** — 提供了零 GPU、极简高性能的纯 CPU Rust 原生 UI 引擎，让 PinCrop 桌面工作台保持极致轻盈。
- **[OnTopReplica](https://github.com/LorenzCK/OnTopReplica)** — Windows 端早期实时窗口局部置顶复制的经典先驱。
- **[Microsoft PowerToys — Crop And Lock](https://learn.microsoft.com/en-us/windows/powertoys/crop-and-lock)** — 微软官方窗口裁剪与置顶工具，启发了我们对多裁剪并发场景的深入改进。
- **[iFloat](https://ifloat.app)**（macOS）与 **[FloPiP](https://github.com/HelloWorldImJoe/FloPiP)**（macOS） — 在现代画中画交互形态、局部裁剪工作流与多源浮窗工作台设计上给予了重要启发。

## License

本项目基于 [MIT License](LICENSE) 开源。
