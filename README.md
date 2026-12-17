# LocalOCR

基于 Rust + Slint 的本地低占用 OCR 桌面工具，面向以下截图场景：

- 屏幕文字和印刷体
- 印刷或手写公式
- 复杂表格
- 自然手写中文、英文和数字

## 当前阶段

当前已包含：

- Slint 原生桌面界面与图片预览
- 打开图片、读取剪贴板截图、复制识别结果
- 五种识别模式：文字、智能识别、公式、表格、手写
- PP-OCRv6 Small 本地 CPU 文字识别（本地补丁 `rapidocr-core` + ONNX Runtime，识别批按文本宽度自适应分桶）
- 智能识别采用两阶段路由：先运行 PP-OCRv6 轻量探测；纯文字直接返回，发现结构信号后才加载 PP-DocLayoutV3，并仅对公式和表格区域启动 VLM
- 独立的 `localocr-worker.exe`、NDJSON/stdio 协议、取消和可配置空闲退出（默认日常响应优先 3 分钟）；VLM 默认独立空闲 30 秒释放
- 全局快捷键 `Ctrl+Alt+O`、多显示器冻结帧框选、DPI 换算、系统托盘驻留和 Windows 开机自启
- 启动默认最小化到托盘；首次手动启动提供约 31 MB 文字快速包一键安装；静默反馈通过托盘气泡提示“已复制”或失败信息，不抢焦点，失败气泡可点击打开主窗口
- 截屏覆盖层支持 Enter 确认、Esc 取消；识别期间可继续截屏并排队一个最新任务
- 截屏快速返回：公式、表格和手写模式从其他应用截屏成功后自动复制结果并回到原窗口（设置页可关闭）
- 文字截屏快速复制：主窗口隐藏时，文字模式先复制到剪贴板并保持主窗口隐藏，整页预览延后到打开主窗口或点击托盘图标时再渲染（默认开启）
- 单实例互斥，重复启动时唤醒已有主窗口
- 模型中心：PP-OCRv6 Small、PaddleOCR-VL 1.8、PP-DocLayoutV3 和 llama.cpp CPU 运行时的下载、取消、断点续传、SHA-256、原子安装和删除
- 公式、表格和手写模式使用 SSE 流式接收 VLM 输出，结果框边生成边显示；整页预览只在最终结果到达后渲染
- 表格模式在已安装版面模型时先裁剪表格区域，再送入 VLM；版面模型缺失时自动回退整图识别
- 按需监管本机 `llama-server`：随机回环端口、随机 API 令牌、健康检查、空闲退出和 Windows Job Object 回收
- 统一文档 AST、OTSL 表格解析、合并单元格网格，以及 Markdown/HTML/CSV/TSV 导出
- 主窗口原图与结果并排、结果直接编辑；整页预览支持 LaTeX/Markdown 与 Typst 双语法、多页合并滚动和整页适配
- 智能识别编辑后仍按 Markdown 结构保留公式与表格块，风险提示显示在结果区醒目警告条
- 设置窗口分为“基础”和“高级 · VLM”两页：基础页管理快捷键、后台常驻、静默反馈、Worker 空闲释放、文字快速复制、截屏快速返回和默认导出；高级页管理 VLM 线程与 CPU/GPU 卸载
- 按模式预检本地模型与运行时，缺少依赖时在截屏前明确提示
- 仍可用 `LOCALOCR_VLM_URL` 连接手动启动的 OpenAI 兼容本地服务
- 供基准测试和批处理使用的 `localocr-cli`

尚未包含：

- 智能识别中的自然手写语义判定（高置信度纯文字可走 OCR，其余情况仍建议手动切换到“手写识别”）
- 单元格级可编辑表格网格
- 识别历史和安装包/发布配置

这些能力按模型验证结果逐步加入，避免过早把大模型和复杂 UI 固化到主进程。当前实现进度见 [docs/architecture.md](docs/architecture.md) 第 15 节。

## 识别组合

| 模式 | 默认引擎 | 说明 |
|---|---|---|
| 文字识别 | PP-OCRv6 Small ONNX | CPU 可运行，首次启动引导安装约 31 MB 模型，识别时绝不联网 |
| 智能识别 | PP-OCRv6 快速路由 + PP-DocLayoutV3 + 按需 VLM | 纯文字不加载版面模型；发现公式、表格或复杂版面后，结构区域才启动 VLM |
| 公式识别 | 本地 VLM | PaddleOCR-VL 1.8 的公式提示，结果为 LaTeX 文本 |
| 表格识别 | 本地 VLM | 解析 PaddleOCR-VL 的 OTSL；界面默认显示 Markdown，可导出 HTML/CSV/TSV |
| 手写识别 | 本地 VLM | 使用文字 OCR 提示；手写结果必须对照原图复核 |

模型调研与手写识别结论见 [docs/model-research.md](docs/model-research.md)，目标进程架构、截图流程、模型管理和实施顺序见 [docs/architecture.md](docs/architecture.md)。

## 整页预览与 Typst

识别结果区提供整页文档预览，正文、公式和表格会一起排版到 A4 页面中，不再只显示公式列表：

- `LaTeX / Markdown`：将 OCR 结果中的正文、`$$...$$` 公式和 Markdown 表格转换为 Typst 后整页渲染。
- `Typst`：直接预览编辑区的 Typst 源码；从 OCR 文本切换过来时会先临时转换，点击“转为 Typst”可写回编辑区继续修改。
- `整页适配 / 适宽查看`：在完整页面概览与按宽度滚动阅读之间切换；多页文档合并为同一个连续预览。
- 编译错误会在预览区显示诊断页面，不会使主窗口退出。

预览使用内嵌 `typst 0.15.1`（Apache-2.0）与 `tylax 0.3.8`（Apache-2.0）：Typst 0.15.1 要求 Rust 1.92+，项目当前要求 Rust 1.95+。不依赖外部 `typst` CLI，也不在预览时联网；内置字体与系统微软雅黑（缺失时回退宋体/黑体）在首次预览时懒加载。

## 运行

环境要求：Rust 1.95 或更高版本；Windows 使用 MSVC 工具链。

```powershell
cargo run -p localocr
```

首次手动启动会引导一键安装约 31 MB 的文字快速包；VLM、版面模型和运行时仍由用户在“模型中心”按需安装。所有模式在识别过程中都不会自动联网。文字识别使用 PP-OCRv6 Small 检测、识别模型和字典，默认位于：

```text
%LOCALAPPDATA%\LocalOCR\models
```

可以用 `LOCALOCR_MODEL_DIR` 指定其他模型目录。

命令行测试：

```powershell
cargo run -p localocr --bin localocr-cli -- --mode text .\sample.png
cargo run -p localocr --bin localocr-cli -- --mode auto --json .\mixed-page.png
cargo run -p localocr --bin localocr-cli -- --mode table --stream .\table.png
cargo run -p localocr --bin localocr-cli -- --mode formula --json .\formula.png
cargo run -p localocr --bin localocr-cli -- model list
cargo run -p localocr --bin localocr-cli -- runtime list
cargo run -p localocr --bin localocr-cli -- layout list
cargo run -p localocr --bin localocr-cli -- text list
```

## 模型中心与本地 VLM

点击主窗口右上角“模型中心”，可分别下载：

- PP-OCRv6 Small 文字模型（约 31 MB，供文字识别和智能识别的轻量探测/正文识别使用）
- PaddleOCR-VL 1.8 官方 GGUF（约 1.82 GB）
- PP-DocLayoutV3 版面模型（约 130.5 MB，仅智能识别检测到结构信号后按需加载）
- llama.cpp 官方 Windows x64 CPU 运行时（约 27 MB；解压后包含 `llama-server.exe`）

下载写入同一目录下的 `.part` 文件，支持断点续传；文件大小与 SHA-256 均通过后才安装。运行时压缩包校验后解压到独立暂存目录，确认 `llama-server.exe` 存在后再原子移动。

模型中心也支持取消下载和删除。Vulkan 运行时目前通过 CLI 安装，设置页选择 GPU 卸载后会优先查找 Vulkan 版本。

公式、表格和手写模式还需要 `llama-server`。应用按以下顺序查找：

1. 环境变量 `LOCALOCR_LLAMA_SERVER` 指向的 `llama-server.exe`
2. 模型中心安装并登记在 `%LOCALAPPDATA%\LocalOCR\runtimes\llama\` 清单中的运行时
3. `%LOCALAPPDATA%\LocalOCR\runtimes\llama\` 下四层目录内的 `llama-server.exe`

找到运行时后，Worker 仅为 VLM 任务启动一个子进程：

- 绑定 `127.0.0.1` 的随机空闲端口并生成每次不同的 API 令牌
- 等待 `/health` 通过后才提交识别请求
- 最后一个 VLM 任务完成后默认经过 30 秒空闲期退出，文字 Worker 会话继续按设置的空闲时间保留
- Worker 取消或崩溃时由 Windows Job Object 回收 `llama-server`
- 默认不传 `-ngl`，保持 CPU 兼容；可设置 `LOCALOCR_VLM_GPU_LAYERS=99` 等启用 GPU 卸载

仅调试时才建议使用外部服务。设置 `LOCALOCR_VLM_URL` 后，Worker 不再自动启动/监管 `llama-server`，而是直接请求该 OpenAI 兼容端点，默认仍为：

```text
http://127.0.0.1:8080/v1/chat/completions
```

纯 CPU 上整图视觉编码可能很慢；应只截取公式或表格区域。已完成的真机冒烟使用 CPU 版 llama.cpp 和 PaddleOCR-VL 1.8：文字、公式、表格和手写单模式均得到可解析结果，智能识别的结构回退路径也能保留公式与跨列合并表格。

设置保存在 `%APPDATA%\LocalOCR\config.toml`，修改后立即生效。基础页可配置快捷键、开机自启、启动最小化、托盘静默反馈、Worker 空闲释放、文字快速复制、截屏快速返回和默认导出格式；高级页可配置 VLM 线程和 CPU/GPU 卸载。文字快速复制模式下，剪贴板写入先于窗口和预览更新，主窗口保持隐藏，点击气泡或托盘图标后才补渲染整页预览。普通日常使用默认保留 Worker 3 分钟，避免间隔截图时反复冷启动；需要省内存可切到 30/60/90 秒。VLM 独立空闲时间通过 `LOCALOCR_VLM_IDLE_SECONDS` 配置。

当前 Release CLI 单样本基线（i5-10400、16 GB、CPU 版 llama.cpp b13265，每次冷启动模型进程）：

| 模式 | 耗时 | 峰值工作集 | 峰值私有内存 |
|---|---:|---:|---:|
| 文字（4 线程、检测输入限幅） | 0.89 秒 | 114.4 MB | 112.8 MB |
| 公式 | 16.58 秒 | 1846.2 MB | 1448.5 MB |
| 表格 | 29.17 秒 | 1899.9 MB | 1466.0 MB |
| 手写 | 23.39 秒 | 1881.4 MB | 1458.8 MB |
| 智能识别（纯文字快速路径） | 0.83–0.92 秒 | 107–121 MB | 97–113 MB |
| 智能识别（结构化混合页） | 33.5 秒 | 2575 MB | 2211 MB |

文字路径将检测输入限制为最长边 1600、最多 150 万像素，避免宽而矮的截图被放大到数千像素；1200×220 样本从 3.45 秒/380.8 MB 降到约 0.89 秒/114 MB，并减少了一行文字被错误拆成多行的问题。包含 175 个文字区域的完整 1080p 界面截图仍约需 6.6 秒，因此截图裁剪大小和热会话 p50/p95 仍需继续测量。

截图到主窗口预览直接复用捕获帧的内存像素生成最长边 1000 px 的缩略图，不再先落盘 PNG 后重新解码；小图不会重复缩放。混合宽度文字页的识别批会按宽度桶重排，仅在总填充宽度成本至少降低 5% 时才拆批，模型输入 batch 固定时自动保留固定批计划。

智能识别纯文字样本平均占用约 2 个 CPU 核（16–17% 总 CPU），Worker 冷启动 0.90 秒、峰值工作集 110.9 MB，热会话 0.44 秒，结束后回落到约 67 MB；结构化混合页平均约 4.9 个 CPU 核（40.6%），采样峰值 55.8%，进程树峰值工作集 2575 MB，主要来自按需启动的 VLM。这些是工程冒烟值，不是完整数据集基准；工作集包含 mmap 文件页，不能当作私有内存。

默认提示词与 PaddleOCR-VL 一致：

- 文字和手写：`OCR:`
- 公式：`Formula Recognition:`
- 表格：`Table Recognition:`

环境变量：

| 变量 | 默认值 |
|---|---|
| `LOCALOCR_MODEL_DIR` | `%LOCALAPPDATA%\LocalOCR\models` |
| `LOCALOCR_RUNTIME_DIR` | `%LOCALAPPDATA%\LocalOCR\runtimes` |
| `LOCALOCR_LLAMA_SERVER` | 自动搜索 `runtimes\llama` |
| `LOCALOCR_TEXT_EP` | `cpu`；设为 `directml` 可使用 DirectML（需用 `--features directml` 构建，且系统具备 DirectML 运行时） |
| `LOCALOCR_LLAMA_RUNTIME` | 自动优先 CPU，再尝试已安装的内置运行时包 |
| `LOCALOCR_LLAMA_LOG` | 空（默认不落盘；设为 `1` 后写入 `logs\llama-server.log`） |
| `LOCALOCR_VLM_URL` | `http://127.0.0.1:8080/v1/chat/completions` |
| `LOCALOCR_VLM_MODEL` | `local-model` |
| `LOCALOCR_VLM_API_KEY` | 空 |
| `LOCALOCR_VLM_TIMEOUT_SECONDS` | `180` |
| `LOCALOCR_VLM_MAX_TOKENS` | `4096` |
| `LOCALOCR_VLM_START_TIMEOUT_SECONDS` | `120` |
| `LOCALOCR_TEXT_THREADS` | 可用核心数，限制在 1–4 |
| `LOCALOCR_TEXT_DET_MAX_SIDE` | `1600`（范围 320–4096） |
| `LOCALOCR_TEXT_DET_MAX_PIXELS` | `1500000`（范围 160000–16777216） |
| `LOCALOCR_VLM_THREADS` | 自动（由 llama.cpp 决定） |
| `LOCALOCR_VLM_GPU_LAYERS` | `0`（仅 CPU；`99` 优先使用 Vulkan 运行时） |
| `LOCALOCR_VLM_MAX_SIDE` | `2048`（范围 320–8192，VLM 输入最长边上限） |
| `LOCALOCR_VLM_MAX_PIXELS` | `4000000`（范围 160000–33554432，VLM 输入总像素上限） |
| `LOCALOCR_VLM_IDLE_SECONDS` | `30`（VLM 子进程独立空闲释放时间，最小 5 秒） |
| `LOCALOCR_WORKER_IDLE_SECONDS` | `180`（日常响应优先 3 分钟） |
| `LOCALOCR_PROMPT_TEXT` | `OCR:` |
| `LOCALOCR_PROMPT_FORMULA` | `Formula Recognition:` |
| `LOCALOCR_PROMPT_TABLE` | `Table Recognition:` |
| `LOCALOCR_PROMPT_HANDWRITING` | `OCR:` |

如果换用 GLM-OCR、MiniCPM-OCR 或 Xiaomi-OCR-0，需要通过对应的提示词环境变量或模型适配层调整，不能假设所有模型使用完全相同的提示。

## 导出

识别完成后点击“导出”，按保存文件扩展名选择格式。默认的“自动”选项会在结果包含结构化表格时建议 HTML，其余结果建议 Markdown：

- `.md`：公式输出 LaTeX，表格转 Markdown；合并单元格无法表达时给出警告
- `.html`：表格保留 `rowspan`/`colspan`，所有模型文本先转义，不执行模型返回的 HTML
- `.csv` / `.tsv`：仅对已解析为结构化网格的表格可用
- `.txt`：纯文本结果

## 验证

```powershell
cargo fmt --all -- --check
cargo test --workspace
cargo check --workspace
```

开发者探针：

```powershell
.\target\debug\localocr.exe --worker-probe .\sample.png
.\target\debug\localocr.exe --capture-probe .\capture.png
```

## Slint 许可

Slint 1.19 的许可证为 GPL-3.0-only、Slint Royalty-free 2.0 或商业许可三选一。发布软件前需要根据开源方式、闭源方式和收入条件确认适用许可。

当前仓库源码采用 MIT 许可；本地补丁的 `crates/rapidocr-core` 保留其 Apache-2.0 许可。第三方依赖和模型的许可证以各自项目说明为准。

## Windows 发布包

先构建 release 产物，再执行打包脚本：

```powershell
cargo build --release --workspace -j 1
pwsh .\scripts\package-release.ps1 -Version 0.1.0 -Backend cpu
```

产物位于 `dist\localocr-0.1.0-win-x64-cpu.zip`，并生成同名 `.sha256`。发布包只包含主程序、Worker、CLI、README 与许可证，不包含截图、测试图片、模型文件或缓存。DirectML 实验包可在单独构建后使用 `-Backend directml` 生成。
