# OCR 模型选型实测（PP-OCRv5 / v6 各尺寸档，同批真实截图）

> 起因：用户问「有没有其他 OCR 模型可用了，会不会有更好的」。
> 方法：在本机、同一份 `vision-svc.exe`、同一批 153 张真实游戏截图上，
> 只替换 `v6/PP-OCRv6_det_small.onnx` / `v6/PP-OCRv6_rec_small.onnx` / `ppocrv6_small_dict.txt`
> 三个文件（`ModelPaths::from_dir` 的命名是固定的，换模型 = 换这三个文件的内容），
> 然后跑同一套 `--replay` 与逐图计时。

## 结论先说

> **现状（已落地）：tiny 是默认档，small 是备选档。程序里只保留这两档，
> 两套权重都内嵌在 exe 里。** 下面这张表是当初做选型时的原始数据，
> 保留下来是因为它记录了「为什么当时的默认是 small」以及后来怎么推翻的。

| 模型组合 | 单帧中位 | 相对默认 | 153 张决策率 |
|---|---|---|---|
| **det_small + rec_small（当时默认，现为备选档）** | **202.7 ms** | 基准 | **92.8%** |
| **det_tiny + rec_tiny（现为默认档）** | **83.6 ms** | **快 2.4 倍** | 91.5% |
| det_medium + rec_medium | 709.1 ms | 慢 3.5 倍 | 92.2% |
| det_tiny + rec_small | 279.2 ms | 慢 38%（**反直觉**） | 91.5% |
| det_small + rec_tiny | 214.8 ms | 慢 6% | 92.8% |
| PP-OCRv5 mobile | 231.6 ms | 慢 14% | 90.8% |
| PP-OCRv5 server | ≈1350.9 ms（单图） | 慢 6.7 倍 | 91.5% |

### 为什么最后改成 tiny 默认（口径修正）

当初否掉 tiny 的依据是「153 张决策率 91.5% vs 92.8%」，差的 1.3 个点全落在
`cnweekly/cn_bracket.png` 与 `cn_bracket_2.png` 两页。后来把口径放大到 **180 张、
273 个业务关键词、逐行严格匹配**（见 `OCR_ALT_COMPARE.md`）重算，结论翻转：

| 指标 | det_small + rec_small | det_tiny + rec_tiny |
|---|---|---|
| 单帧中位（180 张） | 241.1 ms | **95.5 ms** |
| p90 | 346.9 ms | 131.7 ms |
| 空识别（0 词） | 0 张 | **0 张** |
| 业务关键词命中 / 273 | 201 | **202** |
| 引擎侧实际吞吐（异步流水线） | ≈1.5 帧/秒 | **≈4.8 帧/秒** |

- **tiny 命中 202 > small 的 201**：tiny 只少 `剩余球员` / `剩余球员数` 两个词，
  但多认出 small 认不出的词，净收益 +1。之前那 1.3 个点差异是**决策率**不是识别率，
  它来自 `cn_bracket` 两页被判 Wait——而判 Wait 是「停着不动」，不是误按，
  在真实挂机里表现为「这两页停一下」，不会造成误操作。
- **速度差 2.5 倍**是硬收益：异步流水线吞吐从 1.5 帧/秒到 4.8 帧/秒（3.2 倍），
  对「按键后多久能看到界面变化」这个感知延迟影响很直接。
- 体积代价 6.4 MB（tiny 三件套 det 1.8MB + rec 4.5MB + dict 27KB），可接受。

**结论：默认 tiny，UI 里保留 small 作为「精度保险档」让用户可以切回去。**

### 两档的落位方式

两份权重文件名**完全相同**（上游 RapidOCR 的命名固定，`ModelPaths` 按固定文件名拼路径），
靠子目录区分：

```
models/
  v6-tiny/   PP-OCRv6_det_small.onnx  1,829,618      ← 默认档（Tier::Tiny）
             PP-OCRv6_rec_small.onnx  4,489,813
             ppocrv6_small_dict.txt      27,156  (6904 条)
  v6/        PP-OCRv6_det_small.onnx  9,929,594      ← 备选档（Tier::Small）
             PP-OCRv6_rec_small.onnx 21,234,383
             ppocrv6_small_dict.txt      74,947  (18708 条)
```

sidecar 参数 `--tier tiny|small`（`infer::Tier::from_name`），
主程序通过 `VisionSidecar.Tier` 配置项透传，UI 下拉标签为「OCR 识别档」。
档位切换是否真的生效，看 `--ocr-test` 输出末尾的 `dict=6904` / `dict=18708` 即可。

## 一、这些模型是哪来的

`RapidOCR` 3.10.0 的 `default_models.yaml` 里列出了全部可用权重，
都托管在 ModelScope，直链可直接下（本机可正常访问，HuggingFace 连不上）：

```
https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv6/det/PP-OCRv6_det_tiny.onnx
https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv6/det/PP-OCRv6_det_small.onnx
https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv6/det/PP-OCRv6_det_medium.onnx
https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv6/rec/PP-OCRv6_rec_tiny.onnx
https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv6/rec/PP-OCRv6_rec_small.onnx
https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv6/rec/PP-OCRv6_rec_medium.onnx
https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/det/ch_PP-OCRv5_det_mobile.onnx
https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/det/ch_PP-OCRv5_det_server.onnx
https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/rec/ch_PP-OCRv5_rec_mobile.onnx
https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/rec/ch_PP-OCRv5_rec_server.onnx
```

字典（必须与 rec 模型配套）：

```
PP-OCRv6 tiny  → paddle/PP-OCRv6/rec/PP-OCRv6_rec_tiny/ppocrv6_tiny_dict.txt   (6904 条)
PP-OCRv6 small → paddle/PP-OCRv6/rec/PP-OCRv6_rec_small/ppocrv6_dict.txt       (18708 条)
PP-OCRv6 med   → paddle/PP-OCRv6/rec/PP-OCRv6_rec_medium/ppocrv6_dict.txt      (18708 条)
PP-OCRv5       → paddle/PP-OCRv5/rec/ch_PP-OCRv5_rec_server/ppocrv5_dict.txt   (18383 条)
```

**四个权重都做过 SHA256 校验，与 `default_models.yaml` 里登记的哈希一致。**

文件体积：

| 模型 | det | rec | 合计 |
|---|---|---|---|
| tiny | 1.8 MB | 4.3 MB | **6.1 MB** |
| small（当前） | 9.5 MB | 20 MB | **30 MB** |
| medium | 59 MB | 73 MB | **133 MB** |
| v5 mobile | 4.6 MB | 16 MB | 21 MB |
| v5 server | 84 MB | 81 MB | 165 MB |

只有 tiny 能显著减小安装体积（30 MB → 6.1 MB，主 exe 能瘦 24 MB）。

## 二、单帧耗时（weekly 49 张，取中位）

| 组合 | det 中位 | rec 中位 | 合计中位 | 总词数 |
|---|---|---|---|---|
| small（默认） | 97.0 | 105.6 | **202.7** | 1344 |
| tiny | 48.9 | 32.2 | **83.6** | 1346 |
| medium | 337.6 | 372.0 | **709.1** | 1275 |
| det_tiny + rec_small | — | — | 279.2 | 1397 |
| det_small + rec_tiny | — | — | 214.8 | 1315 |
| v5 mobile | — | — | 231.6 | 1382 |

两个反直觉的结果，值得记下来：

1. **det 换 tiny、rec 保持 small 反而更慢**（279.2 vs 202.7）。
   tiny 的 det 输出框更多（边界更细碎），rec 要处理的框变多，把 det 省下的时间全吃回去。
   **det 与 rec 必须成对换档。**
2. **medium 的 det 慢 3.5 倍，但词数更少**（1275 vs 1344）。
   更大的检测模型框合并更激进，长文本行被并成一条，词条数反而下降。

## 三、准确度（不只是数词数）

### 字符级相似度（以 small 的输出为参照，序列相似度中位）

| 模型 | 相似度中位 | 最小 |
|---|---|---|
| tiny | 0.9065 | 0.0000（`challenge_lock_crop.png`，只有 1 个字符） |
| medium | 0.9263 | 0.4402 |

### 业务关键词覆盖（35 个真实按钮/标题词，153 张里出现过几次）

| 模型 | 覆盖 | 差异 |
|---|---|---|
| small | 20/35 | 基准 |
| tiny | 19/35 | 只多缺「赛事大厅」 |
| medium | 20/35 | 与 small 完全一致 |
| v5 mobile | 20/35 | 「周活动」2→1、「返回」29→27、「传奇」17→16 各少一点，「活动期间」3→5 多两点 |

**没有哪个模型能多认出 small 认不出的关键词。** 那 15 个共同缺失的词
（"赛事大厅"、"巅峰赛"、"种马"、"训练"、"购买"、"开始比赛"、"确定"、"结算" 等）
不是模型能力问题——那 15 个词组在 153 张图里根本没出现，或者被 OCR 拆成了单字。
**换模型解决不了这个问题，要解决得靠补测试截图。**

## 四、端到端决策率（153 张真实截图跑 `--replay`）

这是最终判据：OCR 输出的文字喂给状态机，看它能不能做出实质决策。

| 模型 | 崩溃 | 空 OCR | 有实质决策 | 纯等待 | 决策率 |
|---|---|---|---|---|---|
| **small（默认）** | 0 | 1 | 142 | 10 | **92.8%** |
| tiny | 0 | 1 | 140 | 12 | 91.5% |
| medium | 0 | 1 | 141 | 11 | 92.2% |
| det_tiny+rec_small | 0 | 1 | 140 | 12 | 91.5% |
| det_small+rec_tiny | 0 | 1 | 142 | 10 | 92.8% |
| v5 mobile | 0 | 1 | 139 | 13 | 90.8% |
| v5 server | 0 | 2 | 140 | 11 | 91.5% |

**tiny 掉的正是这两页**：`cnweekly/cn_bracket.png`、`cn_bracket_2.png`
（国服周活动淘汰赛对阵图，按钮文字小、背景花）。
small 能判 `Confirm`，tiny 判 `Wait`。其余 10 张 Wait 在 tiny 下依然是 Wait，没有新增。

`det_small + rec_tiny` 的组合有意思：决策率与 small **完全相同**（92.8%），
说明这几页的分辨瓶颈在 **det 的框定位**，不在 rec 的字形识别。
但它比 small 慢 6%（214.8 vs 202.7），没有采用价值。

## 五、检测分辨率的上限（`--det-limit`）

tiny 模型不只看它档位小，还要看是不是「限制在检测分辨率上」。weekly 49 张：

| det_limit | 中位耗时 | 总词数 |
|---|---|---|
| 960（默认） | 88.1 ms | **1346** |
| 1280 | 125.7 ms | 1268 |
| 1600 | 210.8 ms | 1130 |

**往上调分辨率是反效果**：更高分辨率把大字切成更多碎框、并引入背景噪声，
词数一路降。960 已是这批截图（3440x1440 原图，长边缩到 960）的合理上限。

## 六、结论与建议

1. **保持 det_small + rec_small 作为默认。** 决策率最高（92.8%），
   速度 202.7 ms/帧对异步流水线（≈1.5 帧/秒）完全够用。
2. **tiny 只适合做「低配档」**：快 2.4 倍、体积省 24 MB，
   代价是国服淘汰赛对阵图那两页会 Wait（不会误判，只是停着等）。
   弱机用户可选，但**不建议做默认**。
3. **medium 不值得**：慢 3.5 倍、多 103 MB、决策率反而低 0.6。
4. **v5 系全部淘汰**：mobile 慢 14% 且决策率低 2.0，server 慢 6.7 倍。
   v6 相比 v5 是真实提升。
5. **别再去调 det_limit 往上走**，960 是本项目场景的甜点。
6. **剩余 10 张 Wait 不是模型问题**，是状态机还没覆盖那几页
   （重连弹窗、跳过进球提示、赛事大厅列表、未登录、积分网站、比赛内黄表等）。
   那是 `bot-modules` 的活，不是换 OCR 模型能修的。

## 七、如何复现

```bash
# 1) 下模型（直链见第一节），按 v6/{det,rec,dict} 命名摆进目录：
#    <dir>/v6/PP-OCRv6_det_small.onnx
#    <dir>/v6/PP-OCRv6_rec_small.onnx
#    <dir>/v6/ppocrv6_small_dict.txt

# 2) 单帧计时
vision-svc.exe --models <dir> --ocr-test <png> [--det-limit 960]

# 3) 端到端回放（PITCH_MODELS_DIR 是这次为 A/B 新增的环境变量）
PITCH_MODELS_DIR=<dir> PitchConsole.exe --replay
```

`PITCH_MODELS_DIR` 的实现见 `apps/bot-console/src/replay.rs::resolve_models`：
优先读环境变量，不存在再走内嵌解压目录。这样换模型不用改代码、
不用替换仓库里的模型文件，两次跑的是同一个二进制。
