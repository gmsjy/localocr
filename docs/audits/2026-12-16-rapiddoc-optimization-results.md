# RapidDoc 优化后复测：流式、表格裁剪与快速路径

日期：2026-12-16  
基线报告：[2026-12-16-rapiddoc-benchmark.md](2026-12-16-rapiddoc-benchmark.md)

## 1. 本轮改动

- 表格、公式和手写模式改为消费 OpenAI 兼容 SSE，Worker 以 `Partial { delta }` 事件持续回传，主界面边生成边显示。
- 表格模式在已安装 PP-DocLayoutV3 时，先取所有表格框的并集并裁剪，再送入 VLM；裁剪失败或版面模型缺失时回退整图。
- 文字推理增加 DirectML 执行提供者开关 `LOCALOCR_TEXT_EP=directml`，同时保留 CPU 回退。
- 智能识别快速路径降低低置信度容忍门槛，并把“多栏/跨页”判断改为区域两两配对，避免倾斜双页被误当成单列，同时让普通单列书页继续跳过版面模型。

## 2. 智能识别快速路径

`--mode auto` 与 `--mode text` 均为独立进程串行运行，表中为 3 次中位数，单位秒。

| 样本 | 文字模式 | 智能识别 | 路由结果 | 额外开销 |
|---|---:|---:|---|---:|
| `book_single_page.jpg` | 2.36 | 2.48 | 纯文字快速路径 | +0.12 |
| `book_01.jpg` | 2.84 | 4.78 | PP-DocLayoutV3 版面路径 | +1.94 |
| `layout_original_image_01.png` | 2.44 | 4.35 | 版面路径 | +1.91 |

结论：

- 普通单列书页只增加约 0.12 秒完成路由，不再承担版面模型加载成本。
- 倾斜双页仍会进入版面路径，快速路径没有为了“放宽”而误收跨页样本。
- 版面路径的约 1.9 秒额外开销主要来自 PP-DocLayoutV3 加载与推理，符合预期。

## 3. VLM 流式与表格裁剪

使用本机 `llama-server`、PaddleOCR-VL 1.8 GGUF、6 线程，服务已预热后执行 CLI：

```powershell
$env:LOCALOCR_VLM_URL = "http://127.0.0.1:18080/v1/chat/completions"
$env:LOCALOCR_VLM_API_KEY = "<server-key>"
.\target\release\localocr-cli.exe --mode table --stream --json .\benchdata\rapiddoc\table_03.jpg
```

`table_03.jpg` 结果：

| 轮次 | 首段可见 | 总耗时 | 裁剪提示 |
|---|---:|---:|---|
| 第一次请求 | 45.20 s | 59.90 s | 已裁剪 1 个表格区域 |
| 同图第二次请求 | 39.04 s | 53.49 s | 已裁剪 1 个表格区域 |

与基线整图识别对比：

| 路径 | 第一次请求 | 同图第二次请求 |
|---|---:|---:|
| 整图送 VLM（基线） | 91.8 s | 48.5 s |
| 裁剪表格后送 VLM | 59.9 s | 53.5 s |

结论：

- 首屏不再空白等待完整 OTSL：第一次请求在 45.2 秒开始出字，比 59.9 秒总耗时提前约 24.6%。
- 对新表格页，裁剪把第一次请求从 91.8 秒降到 59.9 秒，减少约 34.7%。
- 同图热请求从 48.5 秒变为 53.5 秒，说明每次裁剪都要额外承担约 4～5 秒版面检测；收益主要来自减少 VLM 图像 token 和首次 prefill，而不是热缓存。
- 生成阶段仍受 CPU 解码速度限制，表格样本首字后仍需约 14～20 秒完成剩余 token。

公式流式使用 `latex_04.jpg` 验证：首段在 38.83 秒出现，随后持续输出 LaTeX 增量，说明公式与表格共用同一条 SSE 通道正常。该大图样本随后出现重复答案，测试在 162 秒时人工中止，因此不记录总耗时；这属于模型输出停止条件问题，不是流式传输问题。

## 4. 文字线程与 DirectML

### 4.1 线程数

`img_1.png`，`bench_stages` 独立进程、3 次中位数：

| 识别线程 | 总耗时 |
|---:|---:|
| 4 | 10.47 s |
| 6 | 11.02 s |
| 8 | 11.93 s |

4 线程仍然最快。i5-10400 的 6 个物理核会与检测、图像预处理和运行时线程竞争，继续增加到 6/8 线程没有收益。

批大小 6/12/24 的基线结果仍为 3.13/3.10/3.03 秒，差异在测量噪声内，因此没有继续调大 batch。

### 4.2 DirectML

本机为 Intel UHD Graphics 630。DirectML 版需要单独构建，默认 `target\release` 不含该执行提供者：

```powershell
cargo build --release -p localocr --bin localocr-cli --features directml `
  --target-dir target\dml-target -j 1
$env:LOCALOCR_TEXT_EP = "directml"
.\target\dml-target\release\localocr-cli.exe --mode text --json .\benchdata\rapiddoc\img_1.png
```

`DirectML.dll` 可被 ONNX Runtime 找到，会话能够成功创建并完成识别，不是“缺运行时”的假开启。独立进程串行运行，表中为 3 次中位数：

| 样本 | CPU 中位数 | DirectML 中位数 | 变化 |
|---|---:|---:|---:|
| `book_single_page.jpg` | 2.38 s | 8.94 s | +275% |
| `img_1.png` | 8.96 s | 63.08 s | +604% |

`img_1.png` 的首次 DirectML 进程耗时 280.6 秒，之后稳定在 62.9～63.2 秒；首次运行包含明显的 DirectML 图/着色器编译开销。当前文字模型为约 9.9 MB 检测 + 21.2 MB 识别的小模型，UHD 630 上 DirectML 不仅没有加速，反而因设备/内核启动和算子回退慢 3.7～7.0 倍。因此默认仍保留 CPU 4 线程，DirectML 仅作为可选实验开关。

## 5. 改进后的显示瓶颈

1. **VLM prefill / 首 token**：表格 39～45 秒、公式大图 38.8 秒。流式解决了“生成完才显示”，但用户仍要等待首段内容。
2. **VLM 解码**：表格首字后还需约 14～20 秒；CPU 0.9B 模型约 15.5 token/s 的上限没有变化。
3. **表格裁剪成本**：每次约 4～5 秒版面检测，换取更短的 VLM prefill；热请求净收益不明显，新表格页收益明显。
4. **文字识别**：简单单页约 2.4 秒，复杂图文页约 9 秒；增加线程无收益，DirectML 在本机反而慢 3.7～7.0 倍。
5. **预览渲染**：仍为毫秒到百毫秒级，不是显示瓶颈。

因此下一阶段的重点不再是“等完整结果”或“加大文字 batch”，而是：

- 缩小 VLM 输入图像与提示词，继续降低 prefill；
- 为 VLM 增加可达的 GPU 后端；
- 为长输出增加重复检测、最大 token 和更可靠的停止条件；
- 保持文字路径 CPU 4 线程，除非换用明显更强的量化模型或硬件。

## 6. 验证

```powershell
cargo test --workspace -j 1
cargo fmt --all -- --check
```

- `cargo test --workspace -j 1`：181 个通过，3 个忽略，0 个失败。
- `cargo fmt --all -- --check`：通过。
- 首次不带 `-j 1` 的 workspace 测试因并行编译耗尽 Windows 页面文件（OS error 1455）失败，单线程重跑通过；这是测试环境内存峰值问题。
- `cargo clippy -p localocr-core --lib --no-deps -- -D warnings` 仍报告 6 个与本轮功能无关的既有风格告警（`collapsible_if`、`unnecessary_sort_by`），本轮新增的快速路径逻辑没有 clippy 告警。

## 7. 复现注意

- 快速路径与非快速路径样本必须串行运行，避免多个 ONNX 进程争抢 CPU。
- 流式首段延迟必须用 `--stream` 捕获时间戳；只看最终 `elapsed_ms` 无法区分 prefill 和解码。
- 表格热请求会受 `llama-server` 的 prompt/KV 缓存影响，至少分别记录第一次和同图第二次。
- 表格裁剪提示来自最终 `note`：`已按 PP-DocLayoutV3 裁剪 N 个表格区域后识别`。
