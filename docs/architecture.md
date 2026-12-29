# LocalOCR 架构设计

状态：M0–M4 主体已实现，已完成真机冒烟和 Release 单样本基线，2026-12-14。剩余优化与正式基准见第 15 节。

## 1. 目标与边界

### 目标

- 本地离线识别屏幕文字、公式、表格和自然手写。
- 默认低占用：没有识别任务时，不保留模型会话和推理子进程。
- CPU 快速路径和 VLM 精确路径分离，不要求每台机器都常驻大模型。
- Windows 优先，架构保留 macOS/Linux 扩展空间。
- Rust 负责界面、编排、进程管理、模型管理和后处理；运行时不需要 Python。
- 原始截图默认不落盘、不上传、不写历史。

### 非目标

- 首版不做云端 OCR 回退。
- 首版不把 VLM 常驻在 Slint 主进程。
- 首版不做整页 PDF 或批量书籍数字化。
- 不承诺纯 CPU 上 VLM 具备截图工具的即时响应体验。

### 质量优先级

1. 隐私和离线可靠性
2. 空闲内存与峰值内存
3. 截屏交互延迟
4. 公式、表格、手写准确率
5. 模型可替换性
6. 安装包和模型包体积

## 2. 总体拓扑

目标运行时由最多三个进程组成：

```text
┌────────────────────────────────────────────────────────────┐
│ localocr.exe                                               │
│ Slint UI + AppController + CaptureService + ModelManager   │
│                                                            │
│ UI 线程只处理渲染和事件；禁止执行模型加载、HTTP、文件下载。 │
└──────────────────────────┬─────────────────────────────────┘
                           │ NDJSON / stdio
                           ▼
┌────────────────────────────────────────────────────────────┐
│ localocr-worker.exe                        按需启动、空闲退出 │
│ 单任务串行执行、引擎路由、取消、临时任务目录                │
│                                                            │
│  ├─ RapidTextEngine：PP-OCRv6 ONNX Runtime                 │
│  ├─ LayoutEngine：PP-DocLayoutV3 ONNX（智能识别结构回退）   │
│  └─ VlmEngine：请求本地 llama-server                       │
└──────────────────────────┬─────────────────────────────────┘
                           │ 127.0.0.1 + 随机令牌
                           ▼
┌────────────────────────────────────────────────────────────┐
│ llama-server.exe                           仅 VLM 任务期间存活 │
│ PaddleOCR-VL-1.8 / 其他兼容 GGUF 模型                       │
└────────────────────────────────────────────────────────────┘
```

没有任务时：

- UI 主进程保留。
- `localocr-worker.exe` 在空闲宽限期后退出。
- `llama-server.exe` 在最后一个 VLM 任务完成并经过独立空闲宽限期（默认 30 秒）后退出，不必等文字 Worker 退出。
- 模型文件保留在磁盘，不占用内存和显存。

当前实现已经使用独立的 `localocr-worker.exe` 和按需启动的 `llama-server`。`LOCALOCR_VLM_URL` 仍保留为外部本地服务覆盖入口。

## 3. 进程与线程职责

| 组件 | 负责 | 不负责 |
|---|---|---|
| Slint UI | 窗口、模式切换、缩略图、结果编辑、整页预览、设置、模型中心、遮罩交互 | 网络下载、模型加载、推理、进程等待 |
| AppController | 状态机、任务队列、取消、截图结果转任务、结果格式化、错误映射 | 像素计算、ONNX/HTTP 细节 |
| PreviewController | 后台 Typst 编译与栅格化、只应用最新预览请求 | 识别、网络、模型加载 |
| PackageController | 文字、版面、VLM、运行时包的统一安装/删除状态机与进度展示 | 下载和校验算法本身 |
| CaptureService | 枚举显示器、冻结画面、DPI 坐标换算、裁剪、剪贴板图片 | 识别和模型选择 |
| ModelManager / TextModelManager / LayoutModelManager | 模型目录、下载、断点续传、SHA-256、安装/删除、许可证展示 | 启动推理会话 |
| localocr-worker | 模型会话生命周期、单任务执行、结果归一化、VLM 子进程监管 | 窗口、设置页面、用户交互 |
| llama-server | 加载 GGUF 和执行 VLM 推理 | 业务路由和结果后处理 |

每个进程只允许一个活动识别任务。AppController 最多保留一个活动任务和一个等待中的最新任务；新的截图任务可以替换尚未开始的等待任务，但不能并行拉起多个模型。

## 4. Worker 进程协议

协议采用 stdio 上的换行分隔 JSON，不开放网络端口。

### 请求

```json
{"type":"hello","protocol":2,"client":"localocr/0.2.0"}
{"type":"recognize","id":"job-1","mode":"formula","image_path":"C:\\...\\input.png","options":{"max_pixels":4000000}}
{"type":"cancel","id":"job-1"}
{"type":"shutdown"}
```

### Worker 输出

```json
{"type":"hello","protocol":2,"capabilities":["text","vlm","stream"],"models":["ppocrv6-small"]}
{"type":"progress","id":"job-1","stage":"starting_vlm"}
{"type":"progress","id":"job-1","stage":"recognizing","current":2,"total":5,"detail":"formula"}
{"type":"partial","id":"job-1","delta":"<fcel>项目"}
{"type":"result","id":"job-1","document":{}}
{"type":"error","id":"job-1","code":"MODEL_MISSING","message":"...","retryable":false}
```

约束：

- 图片通过任务目录路径传输，不把大图 Base64 通过 stdio 传输。
- App 创建 `%TEMP%\LocalOCR\jobs\<job-id>\input.png`；由缩略图线程、Worker 完成回调和活动任务共享 `JobResources` 引用计数，最后一个持有者释放后删除，避免预览与清理竞态。
- stdout 只写协议消息；stdout 的日志输出会破坏协议，日志只能写 stderr 或文件。
- VLM 请求使用 SSE 流式解码；Worker 以 `partial` 事件按增量转发文本，`result` 仍是最终规范化结果。App 对增量做 80 ms 节流后写入结果框，整页预览只在最终结果到达后生成。
- 任务结果携带协议版本和模型实例 ID，便于定位模型切换导致的差异。
- Worker 启动握手失败、协议版本不一致或进程退出时，当前任务立即失败，App 负责有界重试一次。

### 取消语义

- 文字识别：向 `rapidocr-core` 传入取消令牌；取消后保留已加载会话。
- VLM：取消令牌中止等待中的异步 HTTP 请求并关闭连接；Worker 与文字热会话保持存活。若 Worker 未在 3 秒内响应，监管层仍会强制回收进程，若 llama-server 未及时释放槽位则结束并重启。
- 取消响应仍然返回同一任务 ID；AppController 结束 UI 任务状态，任务目录等待缩略图和 Worker 回调都释放引用后再删除。

## 5. 核心模块边界

当前阶段保持较小 Workspace，避免过早拆成大量 crate：

```text
crates/
  ocr-core/
    domain/          任务、文档 AST、错误、模式和能力
    routing/         模式到引擎、模型包到适配器的选择
    engines/
      rapid/         PP-OCRv6 ONNX
      vlm/           OpenAI 兼容客户端
      layout/        PP-DocLayoutV3
    normalize/       模型原始输出 → 统一文档 AST
    format/          LaTeX、Markdown、HTML、CSV、JSON 导出
  rapidocr-core/     本地补丁的 ONNX OCR 内核，加入宽度分桶识别批处理

apps/
  localocr/
    controller.rs    AppController 和任务状态机
    capture.rs       屏幕捕获、缩放与裁剪
    capture_flow.rs  冻结帧、Slint 遮罩和选区交互
    package_controller.rs 四类本地包的统一安装/删除状态机
    preview_controller.rs 只保留最新请求的后台整页预览线程
    document_preview.rs 内嵌 Typst 整页排版和 LaTeX/Markdown 转换
    settings.rs、settings_controller.rs 配置模型与设置窗口桥接
    preflight.rs、window_focus.rs、instance.rs、worker_process.rs
    main.rs          Slint 窗口装配与事件桥接
    ui/app-window.slint 主窗口、模型中心、设置和截图遮罩

  localocr-worker/   无界面的推理宿主进程
```

当某个模块开始被 CLI、Worker 或基准工具独立复用时，再提取为单独 crate。

## 6. 引擎与模型路由

### 模式路由

| 模式 | 默认路径 | 备用路径 |
|---|---|---|
| 文字 | PP-OCRv6 Small ONNX，CPU | 无，不自动启动 VLM |
| 公式 | PaddleOCR-VL-1.8 `Formula Recognition:` | Uni-MuMER 手写公式专家，仅在已安装且用户启用时 |
| 表格 | PaddleOCR-VL-1.8 `Table Recognition:` | GLM-OCR / 其他通过同一 VLM 适配器接入 |
| 手写 | PaddleOCR-VL-1.8 `OCR:` | GLM-OCR、MiniCPM-OCR 或 Xiaomi-OCR-0，作为模型包切换 |
| 智能识别（Auto） | PP-OCRv6 先判断纯文字；需要时再由 PP-DocLayoutV3 找区域，公式/表格裁剪后送 VLM | 自然手写语义判定仍不可靠，需手动选择“手写识别” |

### 模型包适配器

模型差异不应扩散到业务代码。每个模型包清单包含：

- 模型族和运行后端：`rapidocr`、`llama_cpp`、`onnx`
- 量化版本、文件列表、大小和 SHA-256
- 能力：支持的模式、语言、手写/公式/表格标记
- 每种模式的提示词
- 解码参数、最大输出 token、输入像素限制
- 原始输出解析器：`plain`、`latex`、`otsl` 等
- 许可证和来源地址
- 最低显存/内存建议和可用后端

`VlmEngine` 只理解通用请求和 OpenAI 兼容协议；PaddleOCR-VL、GLM-OCR、MiniCPM-OCR 的差异由清单中的 profile 表达。只有输出格式或调用方式不兼容时，才增加专用适配器。

### 智能识别流程

```text
原始截图
  → PP-OCRv6 轻量探测，整页只运行一次文字 OCR
  → 快速路由判定：
      高置信度普通文字且无数学符号、短碎片或重复列 → 直接返回纯文字文档
      检测到结构信号 → 加载 PP-DocLayoutV3 ONNX
  → 按阅读顺序得到 text / formula / table 等区域
  → 每个 OCR 行按中心点归属到最小包含它的版面区域
  → 仅落在 text 区域的行进入正文块，并合并同一行碎片
  → formula / table 区域分别裁剪后交 VLM
  → 合并为统一文档 AST
```

纯文字快速路径只加载约 31 MB 的 PP-OCRv6 模型，不创建版面 ONNX 会话，也不启动 `llama-server`；因此智能识别在只安装文字模型时仍可处理普通文字截图。结构回退路径复用这次 OCR 结果，不会重复识别整页；位于表格、公式或其他非正文区域的 OCR 行会被丢弃。自然手写语义判定仍不可靠：高置信度页面可能由 OCR 直接识别，其余情况应手动选择“手写识别”。如果复杂版面缺少版面模型或结构化内容缺少 VLM 依赖，UI 会返回明确错误，不暗中把整张图交给 VLM。

## 7. 截图交互流程

截图采用“先冻结画面，再显示遮罩”，避免把遮罩和主窗口截入图片。

```text
全局热键
  → AppController 进入 Capturing
  → CaptureService 捕获全部显示器的冻结帧
  → 为每个显示器创建 Slint CaptureOverlay 窗口
  → 用户拖拽选区，松开左键即确认（也可 Enter 确认）/ Esc、右键取消
  → 按显示器缩放因子把逻辑选区换算为物理像素
  → 从冻结帧裁剪，写入任务目录
  → 关闭遮罩，提交 Worker 任务
```

平台要点：

- Windows 启用 Per-Monitor DPI Awareness v2。
- 每个显示器单独换算缩放，不把虚拟桌面当成统一坐标系。
- Slint 负责遮罩显示和拖拽交互；截图优先封装在 `CaptureService`，MVP 可用 `xcap`，若高 DPI 或多屏表现不足再替换 Windows Graphics Capture 后端。
- 主窗口预览只加载最长边不超过 1000 px 的缩略图。截屏和剪贴板路径直接把内存像素交给缩略图线程，小图直接复用而不重采样；文件输入才从磁盘解码。不能把 4K 完整截图同时放入 Slint 纹理、裁剪缓存和推理输入。
- 剪贴板截图复用同一裁剪与任务管线，只是跳过遮罩。
- 覆盖层窗口标题固定为 `LocalOCR 截图选区`（与主窗口精确标题 `LocalOCR` 区分），把键盘焦点转发给 `FocusScope`：拖拽松开左键即提交选区（≥8px），有选区时也可 Enter 确认；Esc、右键或取消按钮取消；重复热键在遮罩已打开时被忽略，不弹出主窗口。颜色一律使用 CSS `#RRGGBBAA` 格式。
- 单实例互斥由 `Local\LocalOCR.MainWindow` 负责，进程间唤出走命名手动重置事件 `Local\LocalOCR.ShowMainWindow`（不用外部 Win32 `ShowWindow` 强拽窗口）。主实例后台线程等待事件后投递到 Slint 事件循环，统一通过 `show_main_window` 恢复最小化、调用 Slint `show()` 同步可见状态、强制全窗重绘并置前，避免外部改窗口可见性或最小化恢复导致的软件渲染白屏。
- 主窗口原本隐藏且开启“截屏快速返回”时，记录截图前的 Windows 前台窗口句柄；公式、表格和手写模式识别成功后自动复制结果并恢复该窗口，不弹出主窗口。
- 文字模式开启“文字截屏快速复制”时，先写入剪贴板并保持主窗口隐藏；结果文本仍然暂存，但整页 Typst 预览推迟到点击托盘/气泡或打开主窗口后再渲染。

## 8. 状态机

### AppController

```text
Idle ─┬─ 全局热键 → Capturing ─┐
      └─ 粘贴截图 ─────────────┴→ Queued → Running ─┬→ Completed → Idle
                                        │            ├→ Failed → Idle
                                        └────────────┴→ Cancelled → Idle
```

- `Capturing`：显示遮罩；此时再次触发热键会被忽略。
- `Queued`：最多保留一个等待中的最新任务；识别进行中仍可截屏、打开或粘贴，新任务替换尚未开始的等待任务。
- `Running`：收到 Worker 进度，可取消。
- `Completed / Failed / Cancelled`：结果可编辑、复制或导出；等待队列中的下一任务随后启动，临时文件在最后一个引用释放后删除。

### Worker 与 llama-server

```text
Worker:
Stopped → Starting → Ready → Busy → Ready
                         ↑      │
                         └──────┘
Ready --Worker 空闲 30 秒～5 分钟（默认 3 分钟）--> Stopping → Stopped

llama-server:
Stopped → Starting → HealthCheck → Ready → Busy → Ready
                                      ↑      │
                                      └──────┘
Ready --VLM 独立空闲 30 秒--> Stopping → Stopped
```

- llama-server 绑定 `127.0.0.1` 的临时空闲端口，每次启动生成随机访问令牌。
- 通过 `Command` 参数数组启动，不经过 shell。
- Windows 使用 Job Object 配置“随父进程退出”，防止 Worker 或 UI 崩溃后遗留模型进程。
- llama-server 崩溃时只允许有界重试一次；再次失败返回可读错误，不循环拉起。

### 模型包

```text
NotInstalled → Downloading → Verifying → Ready → InUse
                    │            │
                    └→ Failed ←──┘
Ready → Deleting → NotInstalled
```

下载写入 `.part`，校验 SHA-256 后原子重命名。Worker 不负责下载，只校验并加载已经 `Ready` 的模型包。

## 9. 统一结果模型

引擎原始输出与 UI 输出之间必须有统一文档 AST：

```text
RecognitionDocument
  pages: [Page]

Page
  width, height
  blocks: [Block]

Block
  id, role, bbox
  content: Text | Formula | Table | Handwriting
  engine_id, model_version
  warnings

Table
  rows, cols
  cells: [{ row, col, rowspan, colspan, text, header }]
```

原则：

- VLM 不提供可靠的逐字置信度，不伪造百分比。手写和复杂表格通过原图对照、可编辑和风险提示处理。
- 表格先转成带合并单元格的结构化网格，再导出 HTML、Markdown、CSV/TSV。Markdown 无法表达合并单元格时必须提示降级。
- 默认导出选择“自动”时，控制器按导出时文档 AST 中是否存在结构化表格建议 HTML 或 Markdown；用户在保存对话框中仍然可以覆盖扩展名。
- PaddleOCR-VL 的原始 OTSL 先解析成网格，不能直接拼字符串转 Markdown。
- 原始模型输出可保留在调试信息中，默认 UI 显示归一化结果。
- 公式区分行内和独立公式，默认输出 LaTeX；是否带 `$` / `$$` 由导出设置决定。

## 10. Slint 界面结构

### 窗口

- `MainWindow`：模式选择、缩略图、可编辑结果、复制/导出、任务状态。
- `CaptureOverlay`：每个显示器一个实例，冻结帧背景、暗色遮罩、选区、尺寸提示。
- `SettingsWindow`：“基础”页包含热键、开机自启、启动最小化、托盘静默反馈、文字快速复制、截屏快速返回、空闲释放时间和默认导出格式；“高级 · VLM”页包含推理线程和 GPU 卸载。
- `ModelCenterWindow`：文字模型、VLM、版面模型和运行时的能力、大小、许可证、安装状态、硬件建议和下载进度。

### 状态桥接

- Slint 回调只发送控制命令，不直接调用 OCR 或阻塞 IO。
- AppController 在后台接收 Worker 事件，再通过 Slint 事件循环更新属性。
- 模式选择在界面与 Rust 之间使用稳定的字符串键，不依赖界面数组位置。
- 整页预览由单独后台线程编译和栅格化；新请求会替换未完成请求，过期结果不会覆盖当前编辑内容。
- 四类模型包共用同一安装/删除状态机，安装与删除互斥，取消只作用于进行中的安装。
- 列表使用 Slint `VecModel`；任务结果和模型列表只在 UI 层保留必要字段。
- 结果编辑保存在 UI 文本模型中，导出时由控制器重新解析为文档 AST；智能识别会识别 Markdown 中的公式块和表格块并保留类型。
- 主窗口阶段尽量使用系统字体，不打包大型 CJK 字体以控制安装包体积。
- 正式发布前验证 Slint 无障碍特性的体积和兼容性。

### 整页文档预览

- 预览模块内嵌 Typst 0.15.1，通过 `typst::compile::<PagedDocument>` 排版，再以 `typst-svg::svg_merged` 合并多页并交给 Slint 显示，不启动外部进程。
- OCR 输出的 LaTeX/Markdown 由 `tylax` 转换为 Typst 数学语法；Markdown 标题、列表、引用、表格和独立公式在转换阶段重组为 Typst 文档。
- `LaTeX / Markdown` 页签用于转换预览；`Typst` 页签直接编译编辑区源码，并提供“转为 Typst”把临时转换结果写回编辑区。
- 支持“整页适配”和“适宽查看”，多页文档在一个可滚动视图中连续展示；编译诊断显示为错误页面。
- 内置 Typst 字体和系统微软雅黑（缺失时回退宋体/黑体）只在首次预览时懒加载，无识别结果时不初始化排版字体。

### 交互约束

- 文字模式不需要安装 VLM，但因缺少 PP-OCRv6 文字模型而不就绪时会在截屏前提示到模型中心安装；任何模式在识别时都不会自动下载。
- 选择模式时检查该模式所需模型和运行时，缺少依赖时显示醒目提示；模型中心展示每个模型的大小、许可证、硬件建议和“安装”按钮。
- VLM 正在启动时显示明确阶段：加载模型、检查服务、识别中。
- 取消按钮在排队和运行阶段都可用。
- 手写结果默认并排显示原图裁剪与结果，方便逐字核对。

## 11. 模型与配置存储

```text
%APPDATA%\LocalOCR\
  config.toml
  catalog.json

%LOCALAPPDATA%\LocalOCR\
  models\
    PP-OCRv6_det_small.onnx
    PP-OCRv6_rec_small.onnx
    ppocrv6_dict.txt
    ppocrv6-small.manifest.json
    paddleocr-vl-1.8\<variant>\
    layout\paddleocr-layout-v3\<revision>\
      inference.onnx
      manifest.json
  runtimes\
    llama\<version>\llama-server.exe
  logs\

%TEMP%\LocalOCR\jobs\<job-id>\
  input.png
```

- 配置文件使用 TOML，原子写入：临时文件 → 刷新 → 替换。
- 设置页写入 `config.toml` 并动态重注册快捷键；Worker 配置变化会在空闲或当前任务结束后重建。
- 文字模型、VLM 模型、版面模型和运行时分别由各自的 Manager 安装与校验，Worker 只加载已完整安装的本地文件。
- Catalog 内的模型包必须完成自建样本验证后才能标记为“推荐”。
- 模型下载优先提供国内可达镜像，再回退 Hugging Face；两者文件哈希必须一致。
- 默认不启用识别历史。启用后历史图片和文本使用单独目录，并提供一键清空。

## 12. 低占用策略与验收目标

以下是待实测校准的工程目标，不是当前实测结果：

| 项目 | 目标 |
|---|---|
| UI 空闲内存 | 无任务、无子进程时低于 60 MB |
| 空闲进程 | 宽限期后无 Worker、无 llama-server |
| 文字 OCR 峰值内存 | PP-OCRv6 Small + 1080p 截图低于 300 MB |
| 文字 OCR 延迟 | 主流 4 核桌面 CPU、Release 构建 p50 小于 1 秒、p95 小于 2 秒 |
| VLM | 只在公式、表格、手写任务期间存活，峰值按硬件单独记录 |
| 基础安装包 | 不含模型包时低于 80 MB，待 Release 构建确认 |

实现手段：

- 推理任务严格串行，避免多个 ONNX session 或 VLM 上下文同时增长。
- 文字会话命中后复用，普通日常使用默认空闲 3 分钟退出 Worker；可切换到 30/60/90 秒省内存档位或 5 分钟档位。
- 预览使用缩略图；单模式只把当前截图送入模型，智能识别只把版面模型判定为公式或表格的裁剪块送入 VLM。
- 整页预览字体按需懒加载；未打开预览时不常驻 Typst 字体资产。
- 文字 OCR 的检测输入限制最长边和总像素，宽而矮的截图不再被放大到数千像素。
- 智能识别的文字探测对整页只运行一次；纯文字直接返回，结构回退时复用 OCR 行并按版面框分配，避免重复推理。
- VLM 默认不预热；首个公式、表格或手写任务按需启动，任务结束后默认经过 180 秒独立空闲期释放（`LOCALOCR_VLM_IDLE_SECONDS` 可调，不再受 Worker 空闲周期下限截断），减少连续复杂识别之间约 38 秒的重复冷加载。表格模式默认通过 PP-DocLayoutV3 裁剪表格区域后再送 VLM（`LOCALOCR_TABLE_CROP=0` 可跳过）。
- 训练、量化和模型导出在离线开发流水线完成，不进入应用运行时。

## 13. 安全与隐私

- 应用启动后不访问网络；联网只用于用户主动触发的模型下载和版本更新。
- 不实现云端回退，模型错误时只显示本地修复建议。
- llama-server 只监听回环地址，使用随机端口和每次启动生成的令牌；禁用不需要的 Web UI。
- 临时截图在任务完成且缩略图/回调都释放后删除；启动清理只发生在单实例锁获取成功之后，不会影响其他实例或探针进程。
- 日志默认只记录任务 ID、耗时、错误码和引擎版本，不记录识别正文和完整文件路径。
- 托管 `llama-server` 的 stdout/stderr 默认重定向到空设备，不持久化诊断日志；排障时显式设置 `LOCALOCR_LLAMA_LOG=1` 才会写入 `logs\llama-server.log`。
- 模型文件必须校验哈希；远程模型清单不作为执行代码，只提供下载元数据。
- 模型输出视为不可信文本。导出 HTML 时必须转义表格内容，不能在界面中执行模型返回的 HTML。

## 14. 测试与基准

### 自动化

- 单元测试：结果 AST、表格 OTSL 解析、格式导出、提示词 profile、路由和哈希校验。
- 协议测试：Worker NDJSON 编解码、版本不匹配、取消和超时。
- 集成测试：模拟 OpenAI 服务验证 VLM 超时、阻塞请求取消、错误、数组/字符串响应；本地 HTTP 服务器验证断点续传和校验失败。
- 进程测试：Worker 空闲退出、llama-server 崩溃重启一次、父进程退出后无遗留进程。
- UI 冒烟：Slint 各窗口创建、模式切换、空状态、长文本、缺少模型和大图缩略图。

### 真实截图基准

基准工具与 UI 解耦，直接调用 `ocr-core` 或 Worker：

- 至少 300 张截图，按文字、公式、表格、手写分组。
- 公式：归一化编辑距离和 LaTeX 完全匹配。
- 表格：TEDS、结构完全匹配和合并单元格正确率。
- 手写：字符错误率和整行完全匹配率。
- 性能：冷启动、热启动、p50/p95、峰值 RSS、峰值显存、磁盘占用。

所有模型必须在同一硬件、同一量化档位和同一输入预处理下比较。

### 当前工程冒烟数据

数据来自 Intel i5-10400（6 核 12 线程）、16 GB 内存、UHD 630、Windows、llama.cpp CPU b13265。每个样本都是单次冷启动，CLI 每次调用都会重新加载模型进程；这些数字用于发现回归，不是 p50/p95 基准。

Debug CLI：

| 样本模式 | 耗时 | 进程工作集峰值之和 |
|---|---:|---:|
| 文字 | 15.4 秒 | 358.1 MB |
| 公式 | 16.5 秒 | 1849.6 MB |
| 表格 | 25.1 秒 | 1902.7 MB |
| 手写 | 18.3 秒 | 1884.4 MB |
| 智能识别（整页一次文字 OCR 优化后） | 49.2 秒 | 未单独采样 |

Release CLI（文字 OCR 默认 4 线程 + 检测输入限幅）：

| 样本模式 | 耗时 | 峰值工作集 | 峰值私有内存 |
|---|---:|---:|---:|
| 文字 | 0.89 秒 | 114.4 MB | 112.8 MB |
| 公式 | 16.58 秒 | 1846.2 MB | 1448.5 MB |
| 表格 | 29.17 秒 | 1899.9 MB | 1466.0 MB |
| 手写 | 23.39 秒 | 1881.4 MB | 1458.8 MB |
| 智能识别（纯文字快速路径） | 0.83–0.92 秒 | 107–121 MB | 97–113 MB |
| 智能识别（结构化混合页） | 33.5 秒 | 2575 MB | 2211 MB |

文字路径先解决线程问题：`rapidocr-core` 默认 `intra_threads=1`，调整为最多 4 后 Release 冷启动从约 6.9 秒降到约 3.45 秒；继续增加到 6 线程收益有限且工作集更高，因此默认保留 4 线程，并支持 `LOCALOCR_TEXT_THREADS` 覆盖。

随后解决检测输入膨胀：模型默认把最短边放大到 736，1200×220 的宽截图因此会变成约 4014×736。现在默认按截图尺寸自适应切换检测限幅（细长/中小截图限制放大到 640/409600，常规图 960/921600，大幅页面放宽到 1280/1400000 保小字召回），只改运行时配置、不重载 ONNX 会话；同一 Release 样本降到约 0.89 秒和 114.4 MB 工作集，同时减少了一行文字被拆成多个区域的问题。可用 `LOCALOCR_TEXT_DET_MAX_SIDE` 和 `LOCALOCR_TEXT_DET_MAX_PIXELS` 覆盖。文字单样本已经达到第 12 节的 300 MB 和 1–2 秒目标，但包含 175 个文字区域、接近整屏的 1080p 界面截图仍约需 6.6 秒；高密度截图的 p50/p95、检测限幅精度和热会话复用仍需继续测量。

RapidOCR 官方测试图与本地样本 10 图 × 15 配置的实测见 `benchdata\text-bench-2026-12-28-rows.csv`：4 线程下检测限幅 1600 → 960 使热会话平均 2411 ms → 1803 ms，字符数 10077 → 9948；小图如 `text_rec.jpg`、`short.png` 提速约 2.8 倍且字符数不变；高密整页 `img_1.png` 11184 ms → 9007 ms、字符数 7707 → 7617。默认选 1280 / 100 万像素平衡速度与召回；1→4 线程收益最大，4/5/6 差异有限，因此默认仍限定 1–4 线程。RapidOCR 官方 ORT 配置同样关闭 `enable_cpu_mem_arena` 并采用 `GraphOptimizationLevel::Level3`，项目本地补丁已与其对齐。

智能识别纯文字样本平均占用约 2 个 CPU 核（16–17% 总 CPU）；Worker 冷启动 0.90 秒、峰值工作集 110.9 MB，热会话 0.44 秒，任务结束后保持约 67 MB。结构化混合页平均约 4.9 个 CPU 核（40.6%），250 ms 采样峰值 55.8%，CLI 与 `llama-server` 进程树峰值工作集 2575 MB、私有内存 2211 MB。两者内存相差约 20 倍，验证了先探测、后加载结构模型的资源隔离目标。

工作集包含 GGUF 的 mmap 文件页，不等于私有提交内存或实际需要保留的物理内存。热启动、p50/p95、显存、安装包体积和更大样本集仍待实测。

## 15. 实施顺序

### M0：已完成

- Slint 主窗口
- 图片和剪贴板图片输入
- PP-OCRv6 文字识别
- 本地 OpenAI 兼容 VLM 客户端
- 进程内 Worker 线程与空闲释放
- CLI 和基础调研文档

### M1：截图与进程架构（已实现）

1. `AppController` 串行任务状态、取消、临时目录和错误映射已实现。
2. `localocr-worker.exe`、NDJSON 协议、取消、空闲退出和 Worker 监管已实现。
3. `Ctrl+Alt+O`、冻结帧截图、Slint 多屏遮罩、DPI 换算和托盘驻留已实现，并完成 Windows 真机冒烟。
4. 主窗口使用最长边 1400 px 缩略图。
5. Worker 退出和 llama-server Job Object 回收已实现；没有模型/运行时存在时仍返回明确错误。

### M2：模型管理与真实 VLM（已实现）

1. 已实现内置 Catalog、官方模型哈希、`.part` 续传、镜像回退、SHA-256、原子安装、删除和模型中心窗口。
2. 已实现 llama-server 自动查找、随机回环端口、随机令牌、健康检查、空闲关闭和 Job Object 回收。
3. PaddleOCR-VL 1.8 提示词、图片优先的消息顺序和输出规范化已接入；公式、表格、手写及文字样本已完成真机端到端冒烟，详见第 14 节。
4. 已实现 llama.cpp CPU 运行时下载、SHA-256 校验、解压、清单登记和删除；Vulkan 运行时可通过 CLI 安装，仍可用 `LOCALOCR_LLAMA_SERVER` 覆盖。

### M3：结果质量（部分实现）

1. 统一文档 AST 已实现，文字块保留区域框，公式/表格/手写使用结构化内容。
2. OTSL → 网格 → HTML/Markdown/CSV/TSV 已实现；合并单元格 Markdown 降级带警告，HTML 内容全部转义。
3. 主窗口已实现原图与结果并排、结果文本直接编辑；未编辑时保留原始 AST，编辑后按模式重建，智能识别支持从 Markdown 恢复公式块与表格块，风险提示显示在警告条。单元格级表格网格仍是后续项。
4. 模型中心已覆盖文字模型、VLM、版面模型和 CPU 运行时；设置页已支持快捷键、开机自启、启动最小化、静默反馈、文字快速复制、快速返回、空闲释放、线程、GPU 卸载和默认导出格式。

### M4：混合截图与扩展模型（部分实现）

1. 已接入官方 PP-DocLayoutV3 ONNX，完成自动文字/公式/表格路由；整页只运行一次 PP-OCRv6，并把 OCR 行归属到版面框。自然手写仍需手动模式。
2. ONNX 版面模型与 PP-OCRv6 共享 `OcrRuntime`，避免同一进程创建多个 ORT 环境。
3. GLM-OCR、MiniCPM-OCR、Xiaomi-OCR-0 和 Uni-MuMER 的完整精度/延迟对比尚未完成；当前不加入未经验证的默认模型包。

### 其他待办

- 扩大样本集测量 Release p50/p95、热启动、显存和安装包体积，并继续优化文字 OCR 的延迟与内存。
- 单元格级表格网格编辑，以及智能识别自然手写语义判定。
- 模型中心展示 Vulkan 运行时包和下载进度。
- Slint 最终许可证确认。

## 16. 待确认决策

1. 首发是否只支持 Windows；若只支持 Windows，CaptureService 可以优先使用原生后端。
2. 发布方式是开源、免费闭源还是商业闭源，这决定 Slint 许可证选择。
3. 目标机器是否普遍具备独立显卡或较强核显，这决定 VLM 是否作为一等默认能力。
4. 表格首要导出格式是 HTML、Markdown 还是 CSV/Excel。
5. 是否需要识别历史；默认建议关闭。


### 响应速度与后端实测补充（2026-12-29）

- Worker 启动预热：新增 `WorkerRequest::Warmup` / `WorkerEvent::WarmedUp`，主程序启动 1.2 秒后在后台加载 PP-OCRv6 并用小图跑通算子初始化（不阻塞 UI）。实测单行截图首个真实任务 535 ms → 85 ms。
- 自适应检测限幅：利用 `TextDetector::set_input_limits` 热切换 `cfg.input_limits`（模型输入 H/W 为动态维度，不需要重建会话）。防止 736 最短边放大策略把细长截图放大到超大张量，同时给大图足够像素防漏字。
- DirectML 文字路线：UHD 630 上动态形状算子编译开销极大，官方测试图比 CPU 慢 30–60 倍，正式构建默认不开启 `directml` feature。
- VLM Vulkan：UHD 630 上 `-ngl 20` 与 `-ngl 99` 热态纯推理（约 17 s）与 CPU（16.7 s）持平；热态表格裁剪区域推理 16.7 s 对比整图不裁剪 46.7 s，说明“区域裁剪 + 延长 VLM 空闲驻留（180 s）”比盲目堆 GPU 层数更有效。
