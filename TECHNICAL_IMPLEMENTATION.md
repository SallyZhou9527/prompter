# Windows 语音辅助提词器技术实现方案

## 1. 产品目标

第一阶段产品定位为：

```text
Windows 低配电脑可运行的语音辅助提词器
```

核心目标是尽快打通这一条链路：

```text
Windows 音频输入
→ 本地中文流式语音识别
→ 稿件句子级匹配
→ 当前句高亮
→ 自动平滑滚动
→ 人工兜底控制
```

第一阶段不追求完整活动制作系统，也不优先做复杂视频播放。重点是把“主持人说话时，稿件能稳定跟随滚动”调通。

## 2. 运行环境假设

- 操作系统：Windows
- 电脑：普通低配电脑，无 NVIDIA GPU
- 音频输入：Windows 默认输入设备，后续可选择无线麦克风、USB 声卡等
- 识别方式：本地离线识别，优先 CPU 可运行的小模型
- 输出方式：第一阶段单窗口调试，后续扩展为控制窗口 + HDMI 全屏提词窗口

## 3. 推荐技术栈

```text
桌面框架：Tauri 2
前端：React + TypeScript + Vite
后端：Rust
音频采集：cpal / Windows WASAPI
ASR：sherpa-onnx streaming int8 中文模型
备用 ASR：Vosk 中文小模型
```

选择理由：

- Tauri 比 Electron 更轻，适合低配 Windows 电脑。
- React 便于快速实现调试 UI 和后续控制台。
- Rust 适合接音频、ASR、文件、窗口、性能敏感模块。
- sherpa-onnx 支持离线、流式、CPU、int8 模型，适合实时中文跟随。

## 4. 整体架构

```text
Prompter App
├─ Frontend UI
│  ├─ AudioDeviceSelector
│  ├─ VolumeMeter
│  ├─ TranscriptPanel
│  ├─ ScriptViewer
│  ├─ ControlButtons
│  └─ SettingsPanel
│
├─ Tauri Commands / Events
│  ├─ list_audio_devices()
│  ├─ start_audio_monitor(device_id)
│  ├─ stop_audio_monitor()
│  ├─ load_script()
│  ├─ pause_follow()
│  ├─ resume_follow()
│  ├─ reset_position()
│  ├─ jump_prev_segment()
│  └─ jump_next_segment()
│
├─ Audio Engine
│  ├─ device enumeration
│  ├─ microphone capture
│  ├─ resample to 16k
│  ├─ mono PCM conversion
│  └─ volume level calculation
│
├─ ASR Engine
│  ├─ sherpa-onnx model loader
│  ├─ streaming recognizer
│  ├─ partial result event
│  └─ final result event
│
├─ Script Engine
│  ├─ parse txt / markdown / json
│  ├─ split into segments
│  ├─ split speech into sentences
│  ├─ normalize text
│  └─ build searchable index
│
├─ Alignment Engine
│  ├─ receive ASR text
│  ├─ search nearby script window
│  ├─ fuzzy match
│  ├─ confidence scoring
│  └─ output current sentence / char position
│
├─ Scroll Engine
│  ├─ calculate target sentence
│  ├─ smooth scroll
│  ├─ keep current sentence near center
│  └─ handle pause / low confidence state
│
└─ Session State
   ├─ currentSegmentId
   ├─ currentSentenceIndex
   ├─ followEnabled
   ├─ asrRunning
   ├─ confidence
   └─ selectedAudioDevice
```

## 5. 音频输入实现

第一阶段先实现音频输入和音量监控：

- 枚举 Windows 输入设备。
- 默认选择系统默认输入设备。
- 用户可以手动切换设备。
- 开始/停止音频监听。
- 前端显示实时音量条。
- 后续将音频转换为 ASR 需要的 16kHz 单声道 PCM。

内部目标格式：

```text
sample rate: 16000 Hz
channels: 1
format: float32 or int16 PCM
frame size: 100ms
```

音量事件格式：

```json
{
  "deviceId": "default",
  "level": 0.63,
  "clipping": false
}
```

## 6. ASR 实现

第一版支持两个 ASR 后端：

```text
sherpa-onnx streaming int8 中文模型
Vosk 中文小模型
```

### 6.1 sherpa-onnx

当前开发版已经接入 `sherpa-onnx` Rust SDK。模型目录约定为：

```text
models/asr/<model-name>/
├─ encoder*.onnx
├─ decoder*.onnx
├─ joiner*.onnx
└─ tokens.txt
```

可先使用官方中英双语 streaming Zipformer 模型：

```powershell
.\scripts\download-asr-model.ps1
```

下载完成后重启应用，界面中的 `ASR 模型` 应显示为 `已就绪`。

### 6.2 Vosk

Vosk 的中文小模型体积更小，官方模型页标注 `vosk-model-small-cn-0.22` 为约 42MB，适合低配机器快速试验。下载地址：

```text
https://alphacephei.com/vosk/models/vosk-model-small-cn-0.22.zip
```

模型解压后放到：

```text
models/vosk/model/vosk-model-small-cn-0.22/
```

最终结构示例：

```text
models/vosk/model/vosk-model-small-cn-0.22/
├─ am/
├─ conf/
├─ graph/
└─ ivector/
```

Vosk 还需要 Windows native 运行库。注意：`vosk-api-0.3.50.zip` 是源码包，不包含 Windows 运行库。应下载 Windows 64 位 runtime 包，例如：

```text
https://github.com/alphacep/vosk-api/releases/download/v0.3.45/vosk-win64-0.3.45.zip
```

可以运行脚本自动下载并安装：

```powershell
powershell.exe -ExecutionPolicy Bypass -File .\scripts\install-vosk-runtime.ps1
```

或者手动下载类似 `vosk-win64-*.zip` 的 Windows 64 位包后，把里面这些文件放到：

```text
models/vosk/lib/
```

需要包含：

```text
libvosk.dll
libvosk.lib
libgcc_s_seh-1.dll
libstdc++-6.dll
libwinpthread-1.dll
```

Vosk 采用运行时动态加载。即使 Vosk runtime 缺失，应用也应能启动并使用 sherpa-onnx；只有选择 Vosk 后端时才会加载 `models/vosk/lib/libvosk.dll`。

应用启动时会在界面中显示两个后端的状态：

```text
sherpa-onnx streaming：已就绪 / 未安装
Vosk：已就绪 / 未安装
```

点击“刷新模型”可以重新检测模型文件。

ASR 模块需要通过抽象接口封装，避免前端和业务逻辑绑定到某一个模型：

```rust
trait AsrBackend {
    fn start(&mut self, device_id: String);
    fn stop(&mut self);
    fn accept_audio(&mut self, samples: &[f32]);
    fn partial_result(&self) -> Option<String>;
    fn final_result(&self) -> Option<String>;
}
```

后续可以增加：

```text
VoskBackend
FunAsrBackend
WhisperBackend
```

ASR 输出事件：

```json
{
  "type": "asr_partial",
  "text": "尊敬的各位嘉宾"
}
```

```json
{
  "type": "asr_final",
  "text": "尊敬的各位嘉宾大家晚上好",
  "startMs": 1200,
  "endMs": 3600
}
```

## 7. 稿件格式

第一阶段支持纯文本，后续支持结构化 JSON。

纯文本示例：

```text
尊敬的各位嘉宾，亲爱的朋友们，大家晚上好。

欢迎来到今天的活动现场。

接下来请大家观看一段视频。
```

结构化 JSON 示例：

```json
{
  "title": "活动主持稿",
  "segments": [
    {
      "id": "s1",
      "type": "speech",
      "text": "尊敬的各位嘉宾，亲爱的朋友们，大家晚上好。",
      "voiceFollow": true
    },
    {
      "id": "v1",
      "type": "video",
      "file": "D:/Videos/opening.mp4",
      "voiceFollow": false
    },
    {
      "id": "s2",
      "type": "speech",
      "text": "感谢大家观看刚才的视频。",
      "voiceFollow": true
    }
  ]
}
```

## 8. 文本处理

加载稿件后生成三份数据：

```text
displayText: 用于屏幕显示，保留标点和换行
matchText: 用于匹配，去标点、归一化
indexMap: 匹配文本位置到显示文本位置的映射
```

归一化规则：

- 去掉标点符号。
- 去掉空白。
- 英文转小写。
- 全角转半角。
- 括号内舞台提示可配置为忽略。
- “嗯、啊、这个、然后”等口头语可配置忽略。
- 中文数字和阿拉伯数字转换后续再增强。

句子切分规则：

- 按 `。！？；` 和换行切分。
- 过短句子合并。
- 过长句子按逗号二次切分。

## 9. 对齐算法

第一版实现句子级对齐，稳定后再升级到词级或字级。

每个句子保存：

```ts
type ScriptSentence = {
  id: string
  segmentId: string
  displayText: string
  matchText: string
  displayStart: number
  displayEnd: number
  sentenceIndex: number
}
```

ASR 返回文本后的处理流程：

1. 归一化 ASR 文本。
2. 取最近 2-5 秒识别结果组成 `asrWindowText`。
3. 只搜索当前位置附近的句子，例如前 3 句、后 8 句。
4. 对每个候选句计算相似度。
5. 选择最高分。
6. 分数高于阈值才更新当前位置。
7. 连续低分时保持当前位置，不乱跳。

相似度第一版：

```text
score = 0.6 * levenshtein_similarity + 0.4 * char_ngram_similarity
```

阈值建议：

```text
score >= 0.72: 高置信度，立即更新
score 0.55-0.72: 中置信度，需要连续命中
score < 0.55: 忽略
```

状态机：

```text
FOLLOWING  正常跟随
UNCERTAIN  识别到了内容，但匹配置信度不足
LOST       连续多次匹配失败，等待重新捕获或人工重置
PAUSED     用户暂停，不自动滚动
VIDEO      视频段，不做语音跟随
```

## 10. 滚动策略

- 当前命中句子高亮。
- 高亮句尽量保持在屏幕中间偏上。
- UI 使用平滑滚动动画。
- 每次更新目标位置，不立即跳动。
- 低置信度时不滚动。
- 主持人停顿时保持当前位置。

位置更新事件：

```json
{
  "type": "position_update",
  "segmentId": "s1",
  "sentenceIndex": 4,
  "confidence": 0.81,
  "state": "FOLLOWING"
}
```

## 11. 第一阶段兜底控制

必须保留：

- 暂停/继续。
- 重新捕获当前位置。
- 上一段/上一句。
- 下一段/下一句。

建议快捷键：

```text
Space      暂停/继续
R          重新捕获
ArrowUp    上一句
ArrowDown  下一句
Esc        停止识别
```

重新捕获逻辑：

- 不再限制当前位置附近搜索。
- 在当前段落或整篇稿件内搜索。
- 找到高置信度句子后恢复跟随。

## 12. 第一版 UI

第一版以调试效率优先：

```text
顶部：音频设备选择、开始/停止、音量条
左侧：识别结果、置信度、状态
中间：大字稿件显示、当前句高亮
底部：暂停/继续、重新捕获、上一句、下一句
```

必须显示的调试信息：

- 当前 ASR partial。
- 最近 final text。
- 当前匹配句。
- 当前置信度。
- 当前状态：FOLLOWING / UNCERTAIN / LOST / PAUSED / VIDEO。
- 当前音频输入设备。

## 13. 视频节点处理

第一阶段只预留视频节点。

遇到视频节点时：

```text
进入 VIDEO 状态
暂停语音跟随
显示“视频节点：xxx.mp4”
用户点击下一段后恢复语音跟随
```

第二阶段再实现：

- 全屏视频播放。
- 播放结束自动跳下一段。
- 视频期间冻结 ASR。
- 视频后恢复当前文稿段。

## 14. 开发阶段计划

### 阶段 1：基础壳和音频输入

目标：软件能启动，选择麦克风，看到音量。

交付：

- Tauri 项目。
- React UI。
- 音频设备枚举。
- 默认输入设备。
- 实时音量条。
- 开始/停止采集。

### 阶段 2：ASR 接入

目标：对着麦克风说中文，界面实时显示识别文字。

交付：

- sherpa-onnx 模型配置。
- streaming recognizer。
- partial/final 识别事件。
- ASR 状态显示。
- 识别错误日志。

### 阶段 3：稿件加载和显示

目标：能加载文本稿件，并按句显示。

交付：

- `.txt` 导入。
- 文本归一化。
- 句子切分。
- 大字稿件显示。
- 句子 ID 和位置索引。

### 阶段 4：句子级对齐

目标：说稿件中的话，软件能判断当前说到哪句。

交付：

- ASR 文本窗口。
- 附近句子搜索。
- 模糊匹配评分。
- 当前句高亮。
- 置信度显示。
- LOST / UNCERTAIN 状态。

### 阶段 5：自动滚动

目标：当前句自动滚到合适位置。

交付：

- 当前句居中。
- 平滑滚动。
- 停顿保持。
- 低置信度不滚动。

### 阶段 6：兜底控制

目标：现场可操作。

交付：

- 暂停/继续。
- 重新捕获。
- 上一句/下一句。
- 快捷键。
- 状态恢复逻辑。

### 阶段 7：结构化稿件和视频占位

目标：为正式产品铺底。

交付：

- JSON 稿件格式。
- speech/video segment。
- 视频节点进入 VIDEO 状态。
- 视频节点后恢复 speech 状态。

## 15. 第一版验收标准

- 低配 Windows 电脑 CPU 可承受，UI 不明显卡顿。
- 默认麦克风能被软件枚举并采集。
- 无 NVIDIA GPU 也能运行。
- 识别延迟目标小于 800ms，最多不超过 1.5s。
- 主持人按稿读时，当前句能稳定高亮。
- 停顿时不乱滚。
- 说错几个字不丢失。
- 跳过一句时能在 1-2 句内重新跟上。
- 视频占位段不会继续语音跟随。
- 操作员可用按钮把位置拉回来。

## 16. 主要风险和处理方式

| 风险 | 处理方式 |
| --- | --- |
| 中文 ASR 在低配 CPU 上不够快 | 优先 int8 streaming 模型，必要时提供 Vosk 兜底 |
| ASR 错字影响匹配 | 使用句子级模糊匹配，不做逐字强绑定 |
| 主持人临场发挥导致跑偏 | 低置信度不滚动，提供重新捕获按钮 |
| 视频/音响被麦克风收进去 | 视频段暂停跟随，后续再做回声消除 |
| 纯自动方案不可控 | 第一版就保留暂停、重置、上一句、下一句 |

## 17. 当前开发状态

- [x] 技术实现方案文档
- [x] Tauri + React 项目骨架
- [x] 第一版调试 UI
- [x] 音频设备枚举接口
- [x] 音量监听接口
- [ ] sherpa-onnx ASR 接入
- [ ] 稿件句子级对齐
- [ ] 自动滚动
- [ ] 视频节点占位
