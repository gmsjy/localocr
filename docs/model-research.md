# 截图、公式、表格与手写 OCR 模型调研

调研日期：2026-12-14。

## 结论

当前最合适的产品组合是：

1. **普通屏幕文字**：PP-OCRv6 Small，ONNX Runtime，CPU 运行。
2. **公式、表格、自然手写**：PaddleOCR-VL-1.8，0.9B，通过 llama-server 按需启动。
3. **重点验证的挑战者**：Xiaomi-OCR-0、GLM-OCR、MiniCPM-OCR 1.0。
4. **手写数学公式专用备选**：Uni-MuMER-Qwen3.5-2B，只在前三个通用模型无法满足时引入。

手写识别没有成熟的“小模型通吃”方案。手写中文、手写公式和手写表格需要拆开统计；手写表格尤其缺少独立的小型专用模型。榜单综合分不能代替真实截图测试。

## 通用文档 OCR 模型

| 模型 | 规模与许可 | 公式/表格证据 | 部署情况 | 定位 |
|---|---|---|---|---|
| [PaddleOCR-VL-1.8](https://huggingface.co/PaddlePaddle/PaddleOCR-VL-1.8-GGUF) | 0.9B，Apache-2.0 | OmniDocBench v1.6：综合 97.44，公式 CDM 98.35，表格 TEDS 96.56 | 官方 GGUF、llama.cpp、[PP-DocLayoutV4 ONNX](https://huggingface.co/PaddlePaddle/PP-DocLayoutV4_onnx)、显式支持手写和生僻字 | 默认 VLM |
| [Xiaomi-OCR-0](https://huggingface.co/xiaomi-research/Xiaomi-OCR-0) | 0.8B，Apache-2.0 | 综合 96.83；UniMER 公式 97.84；PubTabNet 表格 92.27；支持手写推导和连笔 | Transformers/vLLM 为主，社区 GGUF | 二号候选 |
| [GLM-OCR](https://docs.bigmodel.cn/cn/guide/models/vlm/glm-ocr) | 0.9B，MIT | OmniDocBench v1.5：综合 94.62，公式 97.62，表格 96.14；针对手写优化 | [llama.cpp 支持](https://github.com/ggml-org/llama.cpp/pull/19677)，ggml-org 提供 GGUF | MIT 许可证备选 |
| [MiniCPM-OCR 1.0](https://github.com/OpenBMB/MiniCPM-OCR/blob/main/docs/minicpm_ocr_1dot0_zh.md) | 1.3B，Apache-2.0 | 公开汇总约公式 98.1、表格 94.4、综合 96.4 | 首日支持 llama.cpp、Ollama、GGUF，含 DSpark 解码加速 | 部署速度优先 |
| [HunyuanOCR 1.5](https://github.com/Tencent-Hunyuan/HunyuanOCR/blob/main/docs/llama_cpp_zh.md) | 1.1B，腾讯社区许可 | 公式和表格处于 95–97 档，手写和多语言较强 | llama.cpp 转换和 DFlash 常见，但需要确认许可地区限制 | 许可证通过后测试 |
| [Uni-MuMER-Qwen3.5-2B](https://matharena.ai/models/uni_mumer_qwen3_2b) | 2.1B，Apache-2.0 | 手写数学公式专用；CROHME 2026 ExpRate 约 82%，高于通用 3B 模型 | 有 GGUF，但需要独立公式路由 | 手写公式专家 |

数据来自模型说明、论文和 [WeVisDoc 汇总](https://github.com/Tencent/WeVisDoc)。不同模型的评测版本、指标和量化方式不同，例如 GLM-OCR 的 94.62 是 OmniDocBench v1.5，PaddleOCR-VL-1.8 的 97.44 是 v1.6；Xiaomi-OCR-0 的 PubTabNet 分数不能与 TEDS 直接比较。

## 手写识别专项判断

### 手写正文

- PaddleOCR-VL-1.8 明确支持手写文字、竖排文字和生僻字，是当前综合首选。
- GLM-OCR 对自然手写进行了针对性优化，许可证为 MIT，应作为独立候选测试。
- Xiaomi-OCR-0 声称可识别手写推导、连笔和草稿，模型更小；但其 llama.cpp 生态弱于 PaddleOCR-VL 和 MiniCPM-OCR。
- HunyuanOCR 在中文手写上有竞争力，但产品采用前必须确认许可证和部署路径。
- 手写场景不能只看 OCRBench 综合分，应单独统计字符错误率、整行完全匹配率和拒识能力。模型可能会把无法辨认的手写“补全”为通顺文字。

### 手写公式

- 通用方案：把裁剪区域直接交给 PaddleOCR-VL-1.8，使用 `Formula Recognition:`。
- 专家方案：如果通用模型在行内公式、多行推导或潦草字迹上错误明显，再测试 Uni-MuMER-Qwen3.5-2B。
- 不建议同时常驻两个 VLM；只在产品确有大量手写数学截图时启用公式专家。

### 手写表格

- 目前缺少可信的 1B 以下手写表格专家，仍应使用 PaddleOCR-VL-1.8、GLM-OCR 或 HunyuanOCR 这类文档 VLM。
- 手写表格最常见的问题不是文字识别，而是漏行、错列、合并单元格和阅读顺序。
- 输出应保留原图对照，并提供手工修改；Markdown 表达不了合并单元格，目标格式应是 HTML 或内部结构化网格，再导出 CSV。

## 资源边界

0.9B VLM 的运行时占用仍是 GB 级：

- PaddleOCR-VL-1.8 官方 BF16 GGUF 模型加视觉投影器约 1.8 GB。
- 量化后整套通常仍在约 1.4–1.8 GB 磁盘空间，运行时内存为 GB 级。
- 社区 CPU 测试中，0.8B 级模型整图识别可达到数十秒，峰值内存约 1.9 GB。截图裁剪会减少视觉编码时间，但纯 CPU 仍不适合承诺即时响应。
- 普通文字使用 PP-OCRv6 Small 时，模型约 31 MB，可以满足低内存快速路径。

因此，VLM 必须作为按需子进程，而不是嵌入 Slint 主进程常驻。空闲后关闭 llama-server 可以将内存和显存真正归还系统。

## 本地与 Rust 落地

- 文字：`rapidocr-core` 0.3.1 + PP-OCRv6 Small ONNX。
- 公式、表格、手写：llama-server + PaddleOCR-VL-1.8 GGUF，OpenAI 兼容接口。
- 自动混合截图：后续使用 PP-DocLayoutV4 ONNX 找区域，文字走 PP-OCRv6，公式和表格走 VLM。
- 输出：公式为 LaTeX；表格保留模型输出并转换为 HTML/Markdown；手写正文为纯文本或 Markdown。

## 自建评测集

建议至少准备 300 张真实截图，分层统计：

- 印刷文字 60 张
- 印刷公式与手写公式各 60 张
- 印刷表格与手写表格各 40 张
- 自然手写中文、英文、数字 40 张

每组再覆盖浅色/深色背景、100%/125%/150% 缩放和不同分辨率。记录：

- 公式：LaTeX 完全匹配、归一化编辑距离
- 表格：TEDS、结构完全匹配、合并单元格正确率
- 手写：字符错误率、整行完全匹配率、人工拒识率
- 性能：p50/p95 延迟、峰值内存、磁盘占用

同一硬件、同一量化档位下比较 PaddleOCR-VL-1.8、Xiaomi-OCR-0、GLM-OCR、MiniCPM-OCR 1.0；手写公式再追加 Uni-MuMER-Qwen3.5-2B。
