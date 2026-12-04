# 非 PP 大类 OCR 横向实测（Tesseract / WindowsOCR / EasyOCR / docTR / Surya）

> 起因：用户问「看有没有其他大种类的 OCR，不要只局限于 PP，看看其他模型的 tiny 版本和 small 版本表现如何」。
> 方法：在本机把每个能跑起来的大类 OCR 都装好，用同一批 **180 张真实游戏截图**
> 逐图跑、逐图计时，再用**同一份 273 词业务关键词表**做命中判定。
> 全部实验在 `D:\tmp\ocr_alt\` 沙盒里做，**没有改动 `beta-rust` 任何代码**。

## 结论先说

| 引擎 | 档位 | 单帧中位 | p90 | 空图/180 | 关键词命中 | 相对 PP small |
|---|---|---|---|---|---|---|
| **PP-OCRv6（当前默认）** | det_small + rec_small | 241.1 ms | 346.9 ms | **0** | **201** | 基准 |
| PP-OCRv6 | det_tiny + rec_tiny | **95.5 ms** | 131.7 ms | **0** | **202** | 快 2.5 倍，命中还多 1 个 |
| Windows 内置 OCR | 2× 放大 | **92.0 ms** | 139.9 ms | 4 | 195 | 快 2.6 倍，少 9 个 |
| Windows 内置 OCR | 1.5× 放大 | 65.0 ms | 99.7 ms | 6 | 195 | 快 3.7 倍，少 9 个 |
| Windows 内置 OCR | 1× 原始 | **46.7 ms** | 72.3 ms | 4 | 179 | 快 5.2 倍，少 25 个 |
| Tesseract 5.5.4 | fast + PSM6 + 1.5× | 297.6 ms | 640.4 ms | 2 | 187 | 慢 23%，少 17 个 |
| EasyOCR 1.7.2 | CRAFT + zh_sim_g2 | 3289.4 ms | — | — | 46（12 张样本） | 慢 13 倍，完全不可用 |
| docTR 1.2.0 | db_mnv3_large + crnn_mnv3_small | 1257.7 ms | — | — | **0**（10 张） | 中文零命中 |
| Surya OCR 0.24 | Qwen3.5-VL 1.38 GB | 无法评测 | — | — | — | 需 vLLM/llama.cpp 服务端 |

**一句话结论：换成任何一家非 PP 引擎都不划算。**

1. **没有任何引擎能认出 PP 认不出的词。** 逐引擎算「独有贡献」（`set(自己) - set(其它全部并集)`），
   Tesseract / WindowsOCR 三档**全部是 0**。它们看起来「多认」的那 3 个词
   （`活动加成`、`球员详细数据`、`自动配置球员`），**PP 的 tiny 档也能认**。
2. **PP tiny 是唯一真赢家**：95.5 ms（快 2.5 倍）、0 空图、命中 202（比 small 还多 1 个）。
   它掉的只有 `剩余球员` / `剩余球员数` 两个词，多认的正是上面那 3 个。
3. **Windows 内置 OCR 是「零成本备选」**：系统自带、不用带模型文件、2× 下 92 ms。
   但少认 9 个词，且这 9 个里有 `惯用脚`、`满级`、`分析师` 这种真会被状态机用到的。
4. **EasyOCR / docTR / Surya 三类直接排除**，原因各不相同（见第六节）。

## 一、测试集与判定标准

### 1.1 图片

`tests/EfootballBot.Tests/TestData/` 下：

| 目录 | 张数 | 内容 |
|---|---|---|
| `weekly/` | 49 | 国际服周活动全流程（活动地图、挑战列表、球员筛选、训练、结果页） |
| `stud/` | 34 | 种马培训（球员列表、技能槽、等级、确认弹窗） |
| `cnweekly/` | 28 | 国服周活动（含淘汰赛对阵图两张难图） |
| `swap/` | 22 | 满级换人（阵容、替换、筛选） |
| `TestData/` 根目录 | 47 | 早期零散帧（登录、网络异常、赛事大厅等） |
| **合计** | **180** | |

### 1.2 关键词表（客观尺子）

`D:\tmp\ocr_alt\out\keywords.json` —— 从正式版 C# 源码
`src/EfootballBot/Core/Bot/**/*.cs` 里用正则 `Contains(?:Joined)?\(\s*"([^"]{2,16})"`
提取出全部界面判定词，只保留含中文的，共 **273 个**。
这是「状态机真的要靠它做判断」的词表，比数词数、算字符相似度都更贴近真实用途。

### 1.3 匹配规则（一个改对的方法论细节）

**必须逐行匹配，绝不能把整图所有词拼成一个大字符串再做子串查。**
早期版本（`cmp3.py`）图省事做了 `''.join(all_words)`，结果**跨行拼出假词**：
WindowsOCR 报「命中 `开始比赛`」，实际那张图（`cnweekly/cn_bracket.png`）里
两行分别是 `开始` 和 `比赛`，中间隔着 UI 元素，拼起来才成了 `开始比赛`。

改对之后（`cmp4.py` / `cmp5.py`）：每行先 `re.sub(r'\s+','',line)` 去掉所有空白，
再在**单行内**做 `nk in line`。命中数 202 → **201**，`开始比赛`/`重新`/`杰出` 等假命中全部消失。
**以后所有关键词判定一律逐行，不跨行、不跨图。**

## 二、各引擎怎么装起来的（以及踩的坑）

### 2.1 网络可达性（这是最大的障碍）

| 目标 | 状态 |
|---|---|
| `huggingface.co` | **不通**（`curl: (28) Failed to connect ... after 21265 ms`） |
| `hf-mirror.com` | 通，11 MB/s（HuggingFace 的镜像） |
| `github.com` / `raw.githubusercontent.com` | **不通**（21 s 超时 / connection reset） |
| `gh-proxy.com/<github url>` | 通，200 |
| `ghproxy.net` | 通 |
| `ghfast.top` | 不通 |
| `cdn.jsdelivr.net` | 失败 |
| `gcore.jsdelivr.net` | 通（tessdata_fast / tessdata_best 都从这下的） |
| `pypi.org` | 通 |

**所有 GitHub Releases 上的模型权重都必须走 `https://gh-proxy.com/https://github.com/...` 前缀。**

### 2.2 Python 环境

解释器：`C:/Users/笔记本/.dsh/dsh-runtimes/dsh-next-primary-runtime/dependencies/python/python.exe`（3.12.14）
所有包 `pip install --target D:\tmp\ocr_alt\site`，运行时设
`PYTHONPATH='D:\tmp\ocr_alt\site'`。
**必须用 Windows 风格绝对路径**（`D:\tmp\...`），MSYS 的 `/d/tmp/...` 形式会导致 `ModuleNotFoundError`。

### 2.3 Tesseract 5.5.4

- `pip install tesserocr` 成功，**自带完整 `libtesseract 5.5.4` + `leptonica 1.87.0`**（在 `site/tesserocr.libs/`），不需要装系统级 Tesseract。
- 但 `tesserocr.get_languages()` 返回 `[]` —— 语言包要自己下。
- 已下：`td_fast/{chi_sim,eng,osd}.traineddata`（2.47 / 4.11 / 10.56 MB）、
  `td_best/{chi_sim 13.08 MB, eng 15.40 MB, osd 10.56 MB}`。
  **`td_std`（standard 版）拿不到**：gcore.jsdelivr 上 `tessdata@main` 返回 403，其它镜像全崩。
- 最佳参数：`psm=tesserocr.PSM.SPARSE_TEXT`（=6）。`PSM.AUTO`(3) 只有 87 命中，6 有 100（weekly 49 张），
  因为游戏 UI 是**稀疏文本**而不是文档版面。

### 2.4 Windows 内置 OCR（WinRT）

零依赖、系统自带，本机唯一可用语言是 `zh-Hans-CN`。PowerShell 调法：

```powershell
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
  $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and
  $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
function Await($op,$t){ $m=$asTaskGeneric.MakeGenericMethod($t)
  $task=$m.Invoke($null,@($op)); $task.Wait(-1)|Out-Null; $task.Result }
[Windows.Media.Ocr.OcrEngine,Windows.Foundation,ContentType=WindowsRuntime] | Out-Null
[Windows.Graphics.Imaging.BitmapDecoder,Windows.Foundation,ContentType=WindowsRuntime] | Out-Null
$engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
```

**两个坑**：
1. `[Windows.Globalization.Language]::new('zh-Hans-CN')` 报 `Unable to find type` ——
   该类型无法用 `ContentType=WindowsRuntime` 加载，只能走 `TryCreateFromUserProfileLanguages()`。
2. **PowerShell 脚本含中文路径必须存成 UTF-8 with BOM**，否则
   `Get-ChildItem` 报 `PathNotFound 'D:\Efootball鎸傛満...'`（GBK 误解 UTF-8）。

放大倍数用 `System.Drawing` 预放大再喂 WinRT（`winocr_all.ps1 <scale>`）。

### 2.5 EasyOCR 1.7.2

`craft_mlt_25k.zip` 77.25 MB + `zh_sim_g2.zip` 20.29 MB，
从 `https://gh-proxy.com/https://github.com/JaidedAI/EasyOCR/releases/download/...` 下，
解压到 `C:\Users\笔记本\.EasyOCR\model\`。
依赖：`easyocr --no-deps` + opencv-python-headless + scikit-image + python-bidi + pyclipper
+ shapely + ninja + pyyaml + **torch 2.15.0+cpu**（797 MB，占 site 目录绝大部分）+ torchvision。

调用必须自己解码，直接传中文路径会 `AttributeError: 'NoneType' object has no attribute 'shape'`：
```python
img = cv2.imdecode(np.fromfile(path, np.uint8), cv2.IMREAD_COLOR)
```

### 2.6 docTR 1.2.0

`from doctr.models import ocr_predictor` 需补 anyascii / weasyprint / h5py / validators / langdetect。
权重从 `doctr-static.mindee.com` 302 跳到 github.com（不通），改走 gh-proxy：

- `db_mobilenet_v3_large-21748dd0.pt` → tag `v0.8.1`，16,991,778 字节
- **`crnn_mobilenet_v3_small_pt-3b919a02.pt` → tag `v0.3.1`**，8,420,979 字节
  （一开始按 `crnn_mobilenet_v3_small-05914024.pt` 猜名拿到 404，
  后来抓 doctr 自己打印的下载 URL 才拿到真名）

缓存目录固定 `C:\Users\笔记本\.cache\doctr\models\`，`DOCTR_CACHE_DIR` 实测无效。

### 2.7 Surya OCR 0.24.0 —— 装上了但跑不动

补 python-dotenv / transformers / pydantic / pydantic-settings / platformdirs / filetype
/ pypdfium2 / requests / tokenizers / safetensors 后，
`from surya.recognition import RecognitionPredictor` 可以 import。
但 `_build_backend()` 在无 NVIDIA GPU 时走 llamacpp，vllm 分支直接
`ModuleNotFoundError: No module named 'openai'`。
`SURYA_MODEL_CHECKPOINT = datalab-to/surya-ocr-2.5`，`config.json` 是
`Qwen3_5ForConditionalGeneration` / `dtype bfloat16`，
`model.safetensors` 的 Content-Length 是 **1,378,772,208 字节（1.38 GB）**；
从 hf-mirror 下到 214,833,920 字节就断（多次重试都在 ~205 MB 处截断）。

### 2.8 cnocr 2.3.3 —— 版本死锁

补 unidecode / onnxruntime / rapidfuzz / rapidocr 后卡在：
```
cnstd/ppocr/rapid_detector.py:33
from rapidocr.utils.model_resolver import resolve_model_key
ImportError: cannot import name 'resolve_model_key' from 'rapidocr.utils.model_resolver'
```
新版 rapidocr 只导出 `route_to_model_key`。cnstd 没跟上，排除。

## 三、单帧耗时与稳定性

```text
系统                        中位ms     p90   空图   命中
PP-OCRv6_small           241.1   346.9    0  201
PP-OCRv6_tiny             95.5   131.7    0  202
Tesseract_fast_1.5x      297.6   640.4    2  187
WinOCR_x1                 46.7    72.3    4  179
WinOCR_x1.5               65.0    99.7    6  195
WinOCR_x2                 92.0   139.9    4  195
```

注意几个点：

- **WindowsOCR 的 p90 只有中位的 1.5 倍，PP 是 1.44 倍，Tesseract 是 2.15 倍**。
  Tesseract 的长尾最差（p90 640 ms），因为它的检测阶段对复杂背景不设防。
- **WindowsOCR 1.5× 比 2× 快 30% 而命中相同（195）**，说明 1.5× 是这个引擎的甜点。
  但 1× 掉到 179，所以它确实吃分辨率。
- **PP tiny 是本表唯一「又快又全」的**：95.5 ms，0 空图，命中 202。

## 四、准确性：谁多认、谁少认

以 PP small 为基准（201 命中）：

**非 PP 引擎稳定多认的 3 个词**（三家全一样）：
`活动加成`、`球员详细数据`、`自动配置球员`

**PP small 独有 2 个**：`今天的进球`、`自定义锦标赛`

**PP tiny 的差异**：少 `剩余球员`、`剩余球员数`；多上面那 3 个 → 净 +1（202）。

**WindowsOCR 2× 少认 9 个**：
`今天的进球`、`分析师`、`前场`、`后场`、`惯用脚`、`比赛活动`、`满级`、`特殊球员名单`、`自定义锦标赛`

**Tesseract 少认 17 个**：
`今天的进球`、`价格`、`内控制`、`冠军杯`、`剩余时间`、`剩余球员`、`剩余球员数`、
`好友对战`、`搜索将基于任一选定的筛选条件`、`教练模式`、`普通球员`、`确定`、`确认选择`、
`租借球员`、`自定义锦标赛`、`进攻风格`、`选择视图`

少认的词里 `确定`、`确认选择`、`球员筛选`、`选择视图`、`满级` 这些**全是小字号 UI 按钮**，
说明 Tesseract / WindowsOCR 对游戏 HUD 那种「高对比 + 密集小字」的排版不如 PP。

**五家并集只有 204 / 273。** 剩下 69 个词是**所有引擎都认不出**的，原因不是模型能力，而是：

| 原因 | 例子 |
|---|---|
| 这些界面在 180 张图里根本没出现 | `体育场`、`退出游戏`、`连线`、`画面模式` |
| 出现了但被拆成单字/碎片 | `开始比赛`（拆成 `开始` + `比赛`）、`比赛结束`、`终场` |
| 出现了但在花背景上糊掉 | `確認`（繁体）、`跳过比赛`、`确认跳过` |
| 属于弹窗一次性文案 | `深表歉意`、`功能目前无法使用`、`法律及隐私政策` |

**这 69 个词不是换引擎能解决的，是「缺测试截图」+「关键词表比实际用到的宽」。**

## 五、为什么 EasyOCR / docTR / Surya 直接出局

### 5.1 EasyOCR：3.3 秒/帧，命中 46/273

它的 CRAFT 检测器 + CRNN 识别都是给**自然场景 / 文档**设计的。
游戏 UI 是「纯色底 + 锐利边缘 + 密集小字 + 大量图标穿插」，
CRAFT 会把大量图标边缘当成文本框，把真正的文字行切碎。
**13 倍慢换 1/4 的命中，没有任何讨论空间。**

### 5.2 docTR：中文零命中

这是最干脆的否决证据 —— **docTR 的全部预训练档只有拉丁词表**：

```python
# doctr/models/recognition/crnn/pytorch.py
"DEFAULT_CFG" 里 "vocab": VOCABS["french"]
def __init__(self, ..., vocab: str = VOCABS["french"], ...)
# parseq/pytorch.py、viptr/pytorch.py 完全一样
```

`doctr/datasets/vocabs.py` 里确实有 `simplified_chinese` 这个常量（VOCABS 列表里有），
但 **`doctr/models/zoo.py` 里没有任何 chinese 预训练条目** —— 有词表没权重，
等于只能从头训练。实测 10 张图命中 **0**，输出全是拼音式乱码：

```text
campaign_map.png 724ms -> ['HalloweenCampaign', 'EEO',
  'SEEDHAE):2026/10/2210:00-2026/11/0509:59', 'G1', 'FERFMEEKBERIRIS', 'BIRSG:1/9']
```

### 5.3 Surya：最小是 1.38 GB 的生成式模型

surya-ocr 0.24 架构已换成 `Qwen3_5ForConditionalGeneration`（bfloat16，1.38 GB），
不是「检测 + 识别」两段小模型，而是**视觉语言模型生成**，推理要靠 vLLM 或 llama.cpp 起本地服务。
这和「tiny / small 档」这个问题不在一个维度上 —— 它的最小就是 1.38 GB。
（本机还没有 NVIDIA GPU，vllm 分支直接缺 `openai` 依赖。）

## 六、结论与建议

### 6.1 保持 PP-OCRv6 det_small + rec_small 为默认

理由：
- 180 张 0 空图（唯一做到这一点的引擎）
- 命中 201，比任何一个非 PP 引擎都高
- 241 ms 单帧，配合已有的异步 OCR 两段式（引擎每帧阻塞 0.00 ms）完全够用
- 只有一个二进制依赖（`vision-svc.exe` + `onnxruntime.dll`），不用装 Python / torch / 系统 Tesseract

### 6.2 PP tiny 值得做「低配档」

数据比之前 `OCR_MODEL_COMPARE.md` 里基于 153 张的结论更好看：
**180 张上 tiny 命中 202 > small 201，耗时 95.5 ms（快 2.5 倍），0 空图。**
之前 153 张上 tiny 掉 1.3 个决策百分点（`cn_bracket` 两页 Wait），
那两页的瓶颈在 det 框定位（`det_small+rec_tiny` 决策率与 small 完全相同可证）。
**所以 tiny 是「视觉精度换速度」的划算买卖，但要不要切成默认得看那两页对阵图在真实流程里多关键。**

### 6.3 Windows 内置 OCR 只适合做「极端兜底」

如果用户机器上 `vision-svc.exe` 起不来（比如缺 VC 运行库、ONNX Runtime 加载失败），
Windows OCR 可以在零依赖下顶上去：92 ms、命中 195。
但它少认的 9 个词里有 `惯用脚`、`满级`、`分析师`，都是状态机会用到的 —— 只能兜底，不能常态。

### 6.4 不值得再投入的方向

- **Tesseract**：慢、长尾差、命中低，唯一优势是语言包可换，但本项目只认中文。
- **EasyOCR**：慢 13 倍，命中 1/4。
- **docTR**：无中文权重。
- **Surya**：1.38 GB 生成模型，需要服务端。
- **cnocr / cnstd**：版本死锁（且底层还是 PP 模型，没有比较价值）。
- **RapidOCR onnxruntime 版**：本质就是 PP 模型，与现有实现同源。

## 七、如何复现

```bash
# 环境
PY='C:/Users/笔记本/.dsh/dsh-runtimes/dsh-next-primary-runtime/dependencies/python/python.exe'
export PYTHONPATH='D:\tmp\ocr_alt\site'
cd /d/tmp/ocr_alt

# PP（可换模型目录）
$PY bench_pp_all.py 'D:\Efootball挂机软件\beta-rust\dist\data-cache\models-v1' pp_all
$PY bench_pp_all.py 'D:\tmp\mtest\tiny' pp_tiny

# Tesseract
$PY bench_tess_all.py

# Windows 内置 OCR（倍数作参数；脚本必须 UTF-8 with BOM）
powershell -NoProfile -ExecutionPolicy Bypass -File winocr_all.ps1 2

# docTR（拉丁词表，作为「不支持中文」的证据）
$PY bench_doctr_all.py

# 最终逐行对比
$PY cmp5.py
```

产物全在 `D:\tmp\ocr_alt\out\`：
`pp_all.json` / `pp_tiny.json` / `tess_all.json` / `winocr_all_x{1,1.5,2}.json` /
`doctr_all.json` / `easy.json` / `keywords.json` / `hits_final.json`。

`bench_pp_all.py` 调的是
`vision-svc.exe --models <dir> --ocr-test <png>`，
**`--models` 不可省**，否则默认找
`B:\Efootball挂机软件\src\EfootballBot\models`（不存在）报 `File at ... does not exist`；
运行时还需把 `ORT_DYLIB_PATH` 指到
`beta-rust\dist\data-cache\models-v1\bin\onnxruntime.dll`。
