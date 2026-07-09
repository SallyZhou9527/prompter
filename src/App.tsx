import {
  Component,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ErrorInfo,
  type ReactNode,
  type RefObject,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { emitTo, listen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { open } from "@tauri-apps/plugin-dialog";

type AudioDevice = {
  id: string;
  name: string;
  isDefault: boolean;
};

type AsrBackend = {
  id: "sherpa-onnx" | "vosk";
  name: string;
  ready: boolean;
  detail: string;
};

type AudioLevelEvent = {
  deviceId: string;
  level: number;
  clipping: boolean;
};

type DiagnosticLevel = {
  level: number;
  clipping: boolean;
};

type AsrSnapshot = {
  partialText: string;
  finalText: string;
  debugMessages: string[];
  sequence: number;
};

type AsrResultEvent = {
  text: string;
  isFinal: boolean;
};

type ImportedScript = {
  sourceType: string;
  sourceName: string;
  summary: string;
  text: string;
};

type DisplayInfo = {
  id: string;
  name: string;
  isPrimary: boolean;
  position: {
    x: number;
    y: number;
  };
  size: {
    width: number;
    height: number;
  };
  scaleFactor: number;
};

type FollowState = "FOLLOWING" | "UNCERTAIN" | "LOST" | "PAUSED" | "VIDEO";
type MatchMode = "partial" | "final";

type ScriptSentence = {
  id: string;
  text: string;
  matchText: string;
};

type MatchCandidate = {
  index: number;
  score: number;
  mode: MatchMode;
  rawScore: number;
};

type AlignmentMemory = {
  pendingIndex: number | null;
  pendingCount: number;
  misses: number;
};

type CaptionState = {
  lines: ScriptSentence[];
  currentIndex: number;
  followState: FollowState;
  matchSummary: string;
  displaySettings: CaptionDisplaySettings;
};

type CaptionDisplaySettings = {
  targetDisplayId: string | null;
  mirrorX: boolean;
  flipY: boolean;
  reverseScroll: boolean;
  fontSize: number;
  lineHeight: number;
  contentWidth: number;
};

const CAPTION_WINDOW_LABEL = "caption";
const CAPTION_STATE_EVENT = "caption-state";
const CAPTION_READY_EVENT = "caption-ready";
const CAPTION_CLOSED_EVENT = "caption-window-closed";
const DISPLAY_LINE_DEFAULT_MAX_CHARS = 24;
const DISPLAY_LINE_MIN_MAX_CHARS = 8;
const DISPLAY_LINE_MAX_LIMIT_CHARS = 60;
const DISPLAY_LINE_MIN_CHARS = 6;
const CAPTION_FONT_SIZE_DEFAULT = 48;
const CAPTION_FONT_SIZE_MIN = 28;
const CAPTION_FONT_SIZE_MAX = 88;
const CAPTION_LINE_HEIGHT_DEFAULT = 1.38;
const CAPTION_LINE_HEIGHT_MIN = 1.1;
const CAPTION_LINE_HEIGHT_MAX = 1.8;
const CAPTION_CONTENT_WIDTH_DEFAULT = 86;
const CAPTION_CONTENT_WIDTH_MIN = 70;
const CAPTION_CONTENT_WIDTH_MAX = 96;

const defaultCaptionDisplaySettings: CaptionDisplaySettings = {
  targetDisplayId: null,
  mirrorX: false,
  flipY: false,
  reverseScroll: false,
  fontSize: CAPTION_FONT_SIZE_DEFAULT,
  lineHeight: CAPTION_LINE_HEIGHT_DEFAULT,
  contentWidth: CAPTION_CONTENT_WIDTH_DEFAULT,
};

const sampleScript = `尊敬的各位嘉宾，亲爱的朋友们，大家晚上好。
欢迎来到今天的活动现场。
接下来请大家观看一段视频。
感谢大家观看刚才的视频，我们继续进入下一个环节。`;

function normalizeText(text: string): string {
  return text
    .toLowerCase()
    .replace(/[^\p{Script=Han}a-z0-9]/gu, "")
    .trim();
}

function getCharLength(text: string): number {
  return Array.from(text).length;
}

function splitAtCharLength(text: string, length: number): [string, string] {
  const chars = Array.from(text);
  return [chars.slice(0, length).join(""), chars.slice(length).join("")];
}

function clampLineMaxChars(value: number): number {
  if (!Number.isFinite(value)) return DISPLAY_LINE_DEFAULT_MAX_CHARS;
  return Math.min(
    DISPLAY_LINE_MAX_LIMIT_CHARS,
    Math.max(DISPLAY_LINE_MIN_MAX_CHARS, Math.round(value)),
  );
}

function clampCaptionFontSize(value: number): number {
  if (!Number.isFinite(value)) return CAPTION_FONT_SIZE_DEFAULT;
  return Math.min(
    CAPTION_FONT_SIZE_MAX,
    Math.max(CAPTION_FONT_SIZE_MIN, Math.round(value)),
  );
}

function clampCaptionLineHeight(value: number): number {
  if (!Number.isFinite(value)) return CAPTION_LINE_HEIGHT_DEFAULT;
  return Math.min(
    CAPTION_LINE_HEIGHT_MAX,
    Math.max(CAPTION_LINE_HEIGHT_MIN, Math.round(value * 100) / 100),
  );
}

function clampCaptionContentWidth(value: number): number {
  if (!Number.isFinite(value)) return CAPTION_CONTENT_WIDTH_DEFAULT;
  return Math.min(
    CAPTION_CONTENT_WIDTH_MAX,
    Math.max(CAPTION_CONTENT_WIDTH_MIN, Math.round(value)),
  );
}

function wrapDisplayLine(text: string, maxChars = DISPLAY_LINE_DEFAULT_MAX_CHARS): string[] {
  const lineMaxChars = clampLineMaxChars(maxChars);
  const lineTargetChars = Math.max(
    DISPLAY_LINE_MIN_CHARS,
    Math.round(lineMaxChars * 0.75),
  );
  const markerSearchMinIndex = Math.max(
    DISPLAY_LINE_MIN_CHARS,
    Math.floor(lineMaxChars * 0.5),
  );
  let remaining = text.replace(/\s+/g, " ").trim();
  const lines: string[] = [];

  while (getCharLength(remaining) > lineMaxChars) {
    const chars = Array.from(remaining);
    const searchText = chars.slice(0, Math.min(chars.length, lineMaxChars)).join("");
    let cutIndex = -1;

    for (const marker of ["，", "、", "；", "：", ",", ";", ":", " "]) {
      const markerIndex = searchText.lastIndexOf(marker);
      if (markerIndex >= markerSearchMinIndex) {
        cutIndex = Math.max(cutIndex, markerIndex + 1);
      }
    }

    if (cutIndex < 0) cutIndex = lineTargetChars;

    const line = chars.slice(0, cutIndex).join("").trim();
    if (line) lines.push(line);
    remaining = chars.slice(cutIndex).join("").trim();
  }

  if (remaining) lines.push(remaining);
  return mergeOrphanDisplayLines(rebalanceShortDisplayLines(lines));
}

function rebalanceShortDisplayLines(lines: string[]): string[] {
  const result = [...lines];

  for (let index = 1; index < result.length; index += 1) {
    const current = result[index].trim();
    const previous = result[index - 1].trim();
    if (getCharLength(current) >= DISPLAY_LINE_MIN_CHARS || getCharLength(previous) < 10) {
      continue;
    }

    const moveCount = Math.min(
      Math.ceil((DISPLAY_LINE_MIN_CHARS - getCharLength(current)) / 2) + 1,
      Math.max(0, getCharLength(previous) - 10),
    );
    if (moveCount <= 0) continue;

    const [newPrevious, moved] = splitAtCharLength(
      previous,
      getCharLength(previous) - moveCount,
    );
    result[index - 1] = newPrevious.trim();
    result[index] = `${moved}${current}`.trim();
  }

  return result.filter(Boolean);
}

function isOrphanDisplayLine(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed) return false;
  if (getCharLength(trimmed) <= 1) return true;
  return getCharLength(trimmed) <= 2 && /^[^\p{Script=Han}a-z0-9]+$/iu.test(trimmed);
}

function mergeOrphanDisplayLines(lines: string[]): string[] {
  const result: string[] = [];

  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;

    if (isOrphanDisplayLine(trimmed) && result.length > 0) {
      result[result.length - 1] = `${result[result.length - 1]}${trimmed}`;
      continue;
    }

    result.push(trimmed);
  }

  return result;
}

function splitTextBlocks(text: string): string[] {
  return text
    .split(/\n{2,}/u)
    .map((block) => block.trim())
    .filter(Boolean);
}

function splitSentences(
  text: string,
  maxChars = DISPLAY_LINE_DEFAULT_MAX_CHARS,
): ScriptSentence[] {
  const displayLines = splitTextBlocks(text)
    .flatMap((block) => block.split(/(?<=[。！？；!?;])|\n+/u))
    .map((sentence) => sentence.trim())
    .filter(Boolean)
    .flatMap((sentence) => wrapDisplayLine(sentence, maxChars));

  return mergeOrphanDisplayLines(displayLines).map((sentence, index) => ({
      id: `sentence-${index}`,
      text: sentence,
      matchText: normalizeText(sentence),
    }));
}
function lcsLength(a: string, b: string): number {
  const previous = new Array(b.length + 1).fill(0);
  const current = new Array(b.length + 1).fill(0);

  for (let i = 1; i <= a.length; i += 1) {
    for (let j = 1; j <= b.length; j += 1) {
      current[j] =
        a[i - 1] === b[j - 1]
          ? previous[j - 1] + 1
          : Math.max(previous[j], current[j - 1]);
    }

    for (let j = 0; j <= b.length; j += 1) {
      previous[j] = current[j];
      current[j] = 0;
    }
  }

  return previous[b.length];
}

function asrCoverageScore(asrText: string, sentenceText: string): number {
  if (!asrText || !sentenceText) return 0;

  const lcs = lcsLength(asrText, sentenceText);
  const asrCoverage = lcs / asrText.length;
  const sentenceCoverage = lcs / sentenceText.length;

  return asrCoverage * 0.75 + sentenceCoverage * 0.25;
}

function uniqueNumbers(values: number[]): number[] {
  return [...new Set(values)].filter((value) => value > 0);
}

function slidingChunkScore(asrText: string, sentenceText: string): number {
  if (!asrText || !sentenceText) return 0;

  const tailLengths = uniqueNumbers([
    Math.min(14, asrText.length),
    Math.min(10, asrText.length),
    Math.min(6, asrText.length),
    Math.min(4, asrText.length),
  ]).filter((length) => length >= Math.min(4, asrText.length));

  let bestScore = 0;

  for (const tailLength of tailLengths) {
    const tail = asrText.slice(-tailLength);
    if (!tail) continue;

    if (sentenceText.includes(tail)) {
      bestScore = Math.max(bestScore, Math.min(0.98, 0.86 + tail.length / 80));
    }

    const minWindow = Math.max(2, tailLength - 2);
    const maxWindow = Math.min(sentenceText.length, tailLength + 4);

    for (let windowLength = minWindow; windowLength <= maxWindow; windowLength += 1) {
      for (let start = 0; start <= sentenceText.length - windowLength; start += 1) {
        const windowText = sentenceText.slice(start, start + windowLength);
        const lcs = lcsLength(tail, windowText);
        const asrCoverage = lcs / tail.length;
        const windowCoverage = lcs / windowText.length;
        const score = asrCoverage * 0.78 + windowCoverage * 0.22;
        bestScore = Math.max(bestScore, score);
      }
    }
  }

  return bestScore;
}

function findBestSentence(
  asrText: string,
  sentences: ScriptSentence[],
  currentIndex: number,
  mode: MatchMode,
): MatchCandidate | null {
  const normalized = normalizeText(asrText);
  const minLength = mode === "partial" ? 2 : 2;
  if (!normalized) return null;
  if (normalized.length < minLength) return null;

  const start = Math.max(0, currentIndex - (mode === "partial" ? 1 : 2));
  const end = Math.min(sentences.length, currentIndex + (mode === "partial" ? 5 : 8));
  let best: MatchCandidate | null = null;

  for (let index = start; index < end; index += 1) {
    if (mode === "partial" && normalized.length < 4 && index > currentIndex + 1) {
      continue;
    }

    const sentenceText = sentences[index].matchText;
    if (!sentenceText) continue;

    const chunkScore = slidingChunkScore(normalized, sentenceText);
    const wholeSentenceScore = asrCoverageScore(normalized, sentenceText) * 0.94;
    const rawScore = Math.max(chunkScore, wholeSentenceScore);
    const distance = index - currentIndex;
    let adjustedScore = rawScore;

    if (distance === 0) adjustedScore += 0.03;
    if (distance === 1) adjustedScore += 0.02;
    if (distance < 0) adjustedScore -= Math.min(0.24, Math.abs(distance) * 0.12);
    if (distance > 1) adjustedScore -= Math.min(0.18, (distance - 1) * 0.05);

    if (!best || adjustedScore > best.score) {
      best = {
        index,
        mode,
        rawScore,
        score: adjustedScore,
      };
    }
  }

  if (!best) return null;

  const distance = best.index - currentIndex;
  let threshold = mode === "partial" ? 0.72 : 0.55;
  if (distance < 0) threshold += 0.14;
  if (distance > 1) threshold += mode === "partial" ? 0.1 : 0.05;
  if (mode === "partial" && distance === 1 && best.rawScore >= 0.86) threshold -= 0.08;
  if (mode === "partial" && normalized.length < 4) threshold += 0.08;

  return best.score >= threshold ? best : null;
}

function clampSentenceIndex(index: number, sentenceCount: number): number {
  if (sentenceCount <= 0) return 0;
  return Math.min(Math.max(index, 0), sentenceCount - 1);
}

function formatFollowState(state: FollowState, matchSummary: string): string {
  if (state === "PAUSED") return "已手动暂停";
  if (state === "UNCERTAIN") return "自动暂停：匹配不稳定";
  if (state === "LOST") return "自动暂停：等待恢复";
  if (state === "VIDEO") return "视频段：未自动跟随";
  if (matchSummary === "等待语音输入") return "自动暂停：等待语音";
  return "自动跟随";
}

function displayLabel(display: DisplayInfo): string {
  const primaryLabel = display.isPrimary ? "主屏" : "屏幕";
  return `${primaryLabel} - ${display.size.width}×${display.size.height}`;
}

function importedScriptLabel(imported: ImportedScript): string {
  const sourceType = imported.sourceType.trim().toUpperCase();
  return sourceType || "已导入";
}

function getCenteredScrollTop(
  viewer: HTMLElement,
  active: HTMLElement,
  targetOffsetPx = 0,
): number {
  const maxScrollTop = Math.max(0, viewer.scrollHeight - viewer.clientHeight);
  const targetTop =
    active.offsetTop - viewer.clientHeight / 2 + active.clientHeight / 2 - targetOffsetPx;
  return Math.min(Math.max(targetTop, 0), maxScrollTop);
}

function useCenteredActiveScroll(
  viewerRef: RefObject<HTMLElement | null>,
  activeIndex: number,
  dataAttribute: string,
  damping = 135,
  targetOffsetPx = 0,
  cancelOnUserScroll = true,
) {
  const animationRef = useRef<number | null>(null);
  const targetTopRef = useRef(0);
  const lastFrameRef = useRef<number | null>(null);
  const activeIndexRef = useRef(activeIndex);

  useEffect(() => {
    activeIndexRef.current = activeIndex;
  }, [activeIndex]);

  useEffect(() => {
    const viewer = viewerRef.current;
    const active = viewer?.querySelector<HTMLElement>(`[${dataAttribute}="${activeIndex}"]`);
    if (!viewer || !active) return;

    targetTopRef.current = getCenteredScrollTop(viewer, active, targetOffsetPx);
    startTracking();
  }, [activeIndex, dataAttribute, targetOffsetPx, viewerRef]);

  useEffect(() => {
    return () => {
      cancelTracking();
    };
  }, []);

  useEffect(() => {
    if (!cancelOnUserScroll) return;

    const viewer = viewerRef.current;
    if (!viewer) return;

    viewer.addEventListener("wheel", cancelTracking, { passive: true });
    viewer.addEventListener("touchstart", cancelTracking, { passive: true });
    viewer.addEventListener("pointerdown", cancelTracking, { passive: true });

    return () => {
      viewer.removeEventListener("wheel", cancelTracking);
      viewer.removeEventListener("touchstart", cancelTracking);
      viewer.removeEventListener("pointerdown", cancelTracking);
    };
  }, [cancelOnUserScroll, viewerRef]);

  function startTracking() {
    if (animationRef.current !== null) return;

    lastFrameRef.current = null;

    const animate = (time: number) => {
      const viewer = viewerRef.current;
      if (!viewer) {
        animationRef.current = null;
        return;
      }

      const active = viewer.querySelector<HTMLElement>(
        `[${dataAttribute}="${activeIndexRef.current}"]`,
      );
      if (active) {
        targetTopRef.current = getCenteredScrollTop(viewer, active, targetOffsetPx);
      }

      const previousTime = lastFrameRef.current ?? time;
      const deltaTime = Math.min(40, time - previousTime);
      lastFrameRef.current = time;

      const distance = targetTopRef.current - viewer.scrollTop;
      const followAmount = 1 - Math.exp(-deltaTime / damping);
      viewer.scrollTop += distance * followAmount;

      if (Math.abs(distance) > 0.6) {
        animationRef.current = window.requestAnimationFrame(animate);
      } else {
        viewer.scrollTop = targetTopRef.current;
        animationRef.current = null;
        lastFrameRef.current = null;
      }
    };

    animationRef.current = window.requestAnimationFrame(animate);
  }

  function cancelTracking() {
    if (animationRef.current !== null) {
      window.cancelAnimationFrame(animationRef.current);
      animationRef.current = null;
    }
    lastFrameRef.current = null;
  }
}

const CAPTION_FOCUS_OFFSET_LINES = -0.75;
const CAPTION_LINE_MARGIN_PX = 30;

function getCaptionFocusOffsetPx(settings: CaptionDisplaySettings): number {
  return (
    (settings.fontSize * settings.lineHeight + CAPTION_LINE_MARGIN_PX) *
    CAPTION_FOCUS_OFFSET_LINES
  );
}

function resolveStableIndex(
  candidate: MatchCandidate,
  currentIndex: number,
  memory: AlignmentMemory,
): number {
  if (
    candidate.mode === "partial" &&
    candidate.index === currentIndex + 1 &&
    candidate.rawScore >= 0.88
  ) {
    memory.pendingIndex = null;
    memory.pendingCount = 0;
    return candidate.index;
  }

  const distance = Math.abs(candidate.index - currentIndex);
  const requiredHits = candidate.mode === "partial" ? (distance > 1 ? 3 : 2) : distance > 1 ? 2 : 1;

  if (candidate.index === currentIndex) {
    memory.pendingIndex = null;
    memory.pendingCount = 0;
    return currentIndex;
  }

  if (memory.pendingIndex === candidate.index) {
    memory.pendingCount += 1;
  } else {
    memory.pendingIndex = candidate.index;
    memory.pendingCount = 1;
  }

  if (memory.pendingCount < requiredHits) {
    return currentIndex;
  }

  memory.pendingIndex = null;
  memory.pendingCount = 0;

  if (candidate.index > currentIndex + 1) return currentIndex + 1;
  if (candidate.index < currentIndex - 1) return currentIndex - 1;
  return candidate.index;
}

function ControlWindow() {
  const [devices, setDevices] = useState<AudioDevice[]>([]);
  const [backends, setBackends] = useState<AsrBackend[]>([]);
  const [displays, setDisplays] = useState<DisplayInfo[]>([]);
  const [selectedDeviceId, setSelectedDeviceId] = useState("default");
  const [selectedBackend, setSelectedBackend] = useState<AsrBackend["id"]>("vosk");
  const [isMonitoring, setIsMonitoring] = useState(false);
  const [isDiagnosing, setIsDiagnosing] = useState(false);
  const [isDisplaySettingsOpen, setIsDisplaySettingsOpen] = useState(false);
  const [captionDisplaySettings, setCaptionDisplaySettings] =
    useState<CaptionDisplaySettings>(defaultCaptionDisplaySettings);
  const [diagnosticLevels, setDiagnosticLevels] = useState<Record<string, DiagnosticLevel>>({});
  const [level, setLevel] = useState(0);
  const [clipping, setClipping] = useState(false);
  const [statusMessage, setStatusMessage] = useState("等待选择音频输入");
  const [scriptText, setScriptText] = useState(sampleScript);
  const [scriptSourceLabel, setScriptSourceLabel] = useState("手动输入");
  const [currentSentence, setCurrentSentence] = useState(0);
  const [followState, setFollowState] = useState<FollowState>("PAUSED");
  const [partialText, setPartialText] = useState("");
  const [finalText, setFinalText] = useState("");
  const [debugMessages, setDebugMessages] = useState<string[]>([]);
  const [matchSummary, setMatchSummary] = useState("等待识别");
  const [isEditingScript, setIsEditingScript] = useState(false);
  const scriptViewerRef = useRef<HTMLDivElement | null>(null);
  const currentSentenceRef = useRef(0);
  const lastSnapshotSequenceRef = useRef(0);
  const lastProcessedAsrRef = useRef("");
  const alignmentMemoryRef = useRef<AlignmentMemory>({
    pendingIndex: null,
    pendingCount: 0,
    misses: 0,
  });

  const sentences = useMemo(() => splitSentences(scriptText), [scriptText]);
  const activeBackend = backends.find((backend) => backend.id === selectedBackend);
  const selectedDisplay = displays.find(
    (display) => display.id === captionDisplaySettings.targetDisplayId,
  );
  const controlDisplaySentences = useMemo(
    () => sentences.map((sentence, index) => ({ sentence, index })),
    [sentences],
  );
  const captionPreviewStyle = {
    "--caption-preview-font-size": `${captionDisplaySettings.fontSize}px`,
    "--caption-preview-line-height": `${captionDisplaySettings.lineHeight}`,
    "--caption-content-width": `${captionDisplaySettings.contentWidth}%`,
  } as CSSProperties;
  const captionState = useMemo<CaptionState>(
    () => ({
      lines: sentences,
      currentIndex: currentSentence,
      followState,
      matchSummary,
      displaySettings: captionDisplaySettings,
    }),
    [sentences, currentSentence, followState, matchSummary, captionDisplaySettings],
  );
  const captionStateRef = useRef(captionState);

  useCenteredActiveScroll(scriptViewerRef, currentSentence, "data-sentence-index");

  useEffect(() => {
    void refreshDevices();
    void refreshBackends();
    void refreshDisplays();

    const audioLevelPromise = listen<AudioLevelEvent>("audio-level", (event) => {
      setLevel(event.payload.level);
      setClipping(event.payload.clipping);
    });
    const diagnosticLevelPromise = listen<AudioLevelEvent>("diagnostic-audio-level", (event) => {
      setDiagnosticLevels((levels) => ({
        ...levels,
        [event.payload.deviceId]: {
          level: event.payload.level,
          clipping: event.payload.clipping,
        },
      }));
    });

    return () => {
      void audioLevelPromise.then((unlisten) => unlisten());
      void diagnosticLevelPromise.then((unlisten) => unlisten());
      void invoke("stop_input_diagnostics");
    };
  }, []);

  useEffect(() => {
    if (!isMonitoring) return;

    const timer = window.setInterval(() => {
      void pollAsrSnapshot();
    }, 250);

    return () => window.clearInterval(timer);
  }, [isMonitoring, sentences, followState]);

  useEffect(() => {
    if (!isMonitoring) return;

    const resultPromise = listen<AsrResultEvent>("asr-result", (event) => {
      processRecognizedText(
        event.payload.text,
        event.payload.isFinal ? "final" : "partial",
      );
    });

    return () => {
      void resultPromise.then((unlisten) => unlisten());
    };
  }, [isMonitoring, sentences, followState]);

  useEffect(() => {
    currentSentenceRef.current = currentSentence;
  }, [currentSentence]);

  useEffect(() => {
    captionStateRef.current = captionState;
    void sendCaptionState(captionState);
  }, [captionState]);

  useEffect(() => {
    const readyPromise = listen(CAPTION_READY_EVENT, () => {
      void sendCaptionState(captionStateRef.current);
    });
    const closedPromise = listen(CAPTION_CLOSED_EVENT, () => {
      setIsMonitoring(false);
      setLevel(0);
      setClipping(false);
      setFollowState("PAUSED");
      setStatusMessage("字幕窗口已关闭，演讲已结束");
    });

    return () => {
      void readyPromise.then((unlisten) => unlisten());
      void closedPromise.then((unlisten) => unlisten());
    };
  }, []);

  useEffect(() => {
    setCurrentSentence((index) => {
      const next = clampSentenceIndex(index, sentences.length);
      currentSentenceRef.current = next;
      return next;
    });
    alignmentMemoryRef.current = {
      pendingIndex: null,
      pendingCount: 0,
      misses: 0,
    };
  }, [sentences.length]);

  async function sendCaptionState(state: CaptionState) {
    try {
      await emitTo(CAPTION_WINDOW_LABEL, CAPTION_STATE_EVENT, state);
    } catch {
      // The caption window is optional and may be closed while the control window stays open.
    }
  }

  async function pollAsrSnapshot() {
    const snapshot = await invoke<AsrSnapshot>("get_asr_snapshot");
    if (snapshot.sequence === lastSnapshotSequenceRef.current) return;

    lastSnapshotSequenceRef.current = snapshot.sequence;
    setPartialText(snapshot.partialText);
    setFinalText(snapshot.finalText);
    setDebugMessages(snapshot.debugMessages);

    const finalLines = snapshot.finalText.split("\n").filter(Boolean);
    const latestFinal = finalLines[finalLines.length - 1] ?? "";
    const activeText = snapshot.partialText || latestFinal;
    processRecognizedText(activeText, snapshot.partialText ? "partial" : "final");
  }

  function processRecognizedText(activeText: string, mode: MatchMode) {
    if (followState === "PAUSED" || followState === "VIDEO") {
      setMatchSummary(followState === "PAUSED" ? "已暂停跟随" : "未自动跟随");
      return;
    }

    if (!activeText) {
      setMatchSummary("等待语音输入");
      return;
    }

    const normalized = normalizeText(activeText);
    if (!normalized) {
      setMatchSummary("等待语音输入");
      return;
    }

    const processKey = `${mode}:${normalized}`;
    if (processKey === lastProcessedAsrRef.current) return;
    lastProcessedAsrRef.current = processKey;

    const currentIndex = currentSentenceRef.current;
    const candidate = findBestSentence(activeText, sentences, currentIndex, mode);

    if (!candidate) {
      alignmentMemoryRef.current.misses += 1;
      setFollowState(alignmentMemoryRef.current.misses > 8 ? "LOST" : "UNCERTAIN");
      setMatchSummary("未稳定匹配");
      return;
    }

    alignmentMemoryRef.current.misses = 0;
    setFollowState("FOLLOWING");
    setMatchSummary(
      `${candidate.mode === "partial" ? "实时" : "确认"}片段 ${Math.round(
        candidate.rawScore * 100,
      )}%`,
    );

    const nextIndex = clampSentenceIndex(
      resolveStableIndex(candidate, currentIndex, alignmentMemoryRef.current),
      sentences.length,
    );

    if (nextIndex !== currentIndex) {
      currentSentenceRef.current = nextIndex;
      setCurrentSentence(nextIndex);
    }
  }

  async function refreshDevices() {
    try {
      const result = await invoke<AudioDevice[]>("list_audio_devices");
      setDevices(result);
      const defaultDevice = result.find((device) => device.isDefault);
      setSelectedDeviceId(defaultDevice?.id ?? result[0]?.id ?? "default");
      setStatusMessage(result.length > 0 ? "已读取音频输入设备" : "没有找到音频输入设备");
    } catch (error) {
      setStatusMessage(`读取音频设备失败：${String(error)}`);
    }
  }

  async function refreshBackends() {
    try {
      const result = await invoke<AsrBackend[]>("list_asr_backends");
      setBackends(result);

      const readyBackend =
        result.find((backend) => backend.id === "vosk" && backend.ready) ??
        result.find((backend) => backend.ready);
      if (readyBackend) {
        setSelectedBackend(readyBackend.id);
      }

      setStatusMessage(
        readyBackend ? "离线语音识别已就绪" : "离线语音识别模型未就绪",
      );
    } catch (error) {
      setStatusMessage(`读取离线语音识别状态失败：${String(error)}`);
    }
  }

  async function refreshDisplays() {
    try {
      const result = await invoke<DisplayInfo[]>("list_displays");
      setDisplays(result);
      setCaptionDisplaySettings((settings) => {
        if (settings.targetDisplayId && result.some((display) => display.id === settings.targetDisplayId)) {
          return settings;
        }

        const fallbackDisplay = result.find((display) => display.isPrimary) ?? result[0];
        return {
          ...settings,
          targetDisplayId: fallbackDisplay?.id ?? null,
        };
      });
    } catch (error) {
      setStatusMessage(`读取显示器失败：${String(error)}`);
    }
  }

  function updateCaptionDisplaySettings(update: Partial<CaptionDisplaySettings>) {
    setCaptionDisplaySettings((settings) => ({
      ...settings,
      ...update,
      fontSize:
        update.fontSize === undefined
          ? settings.fontSize
          : clampCaptionFontSize(update.fontSize),
      lineHeight:
        update.lineHeight === undefined
          ? settings.lineHeight
          : clampCaptionLineHeight(update.lineHeight),
      contentWidth:
        update.contentWidth === undefined
          ? settings.contentWidth
          : clampCaptionContentWidth(update.contentWidth),
    }));
  }

  async function startMonitoring() {
    try {
      if (isDiagnosing) {
        await stopInputDiagnostics();
      }
      setPartialText("");
      setFinalText("");
      setDebugMessages([]);
      setMatchSummary("等待识别");
      setIsEditingScript(false);
      setIsDisplaySettingsOpen(false);
      lastSnapshotSequenceRef.current = 0;
      lastProcessedAsrRef.current = "";
      alignmentMemoryRef.current = {
        pendingIndex: null,
        pendingCount: 0,
        misses: 0,
      };
      await invoke("start_audio_monitor", {
        deviceId: selectedDeviceId,
        backend: selectedBackend,
      });
      await invoke("show_caption_window", {
        targetDisplayId: captionDisplaySettings.targetDisplayId,
      });
      setIsMonitoring(true);
      setFollowState("FOLLOWING");
      void sendCaptionState({
        lines: sentences,
        currentIndex: currentSentenceRef.current,
        followState: "FOLLOWING",
        matchSummary: "等待识别",
        displaySettings: captionDisplaySettings,
      });
      setStatusMessage(
        activeBackend?.ready
          ? "正在使用本地离线语音识别"
          : "正在监听音频输入，但离线语音识别模型尚未就绪",
      );
    } catch (error) {
      setStatusMessage(`启动监听失败：${String(error)}`);
    }
  }

  async function stopMonitoring() {
    try {
      await invoke("stop_audio_monitor");
      setIsMonitoring(false);
      setLevel(0);
      setFollowState("PAUSED");
      setStatusMessage("演讲已结束");
    } catch (error) {
      setStatusMessage(`结束演讲失败：${String(error)}`);
    }
  }

  async function startInputDiagnostics() {
    try {
      await refreshDevices();
      setDiagnosticLevels({});
      await invoke("start_input_diagnostics");
      setIsDiagnosing(true);
      setStatusMessage("输入诊断已启动，请对着麦克风说话观察电平");
    } catch (error) {
      setIsDiagnosing(false);
      setStatusMessage(`启动输入诊断失败：${String(error)}`);
    }
  }

  async function stopInputDiagnostics() {
    try {
      await invoke("stop_input_diagnostics");
      setIsDiagnosing(false);
      setDiagnosticLevels({});
      setStatusMessage("输入诊断已停止");
    } catch (error) {
      setStatusMessage(`停止输入诊断失败：${String(error)}`);
    }
  }

  async function importScriptFile() {
    try {
      const selected = await open({
        multiple: false,
        filters: [
          {
            name: "Script files",
            extensions: ["txt", "md", "pptx", "docx"],
          },
        ],
      });

      if (typeof selected !== "string") return;

      const imported = await invoke<ImportedScript>("import_script_file", { path: selected });
      setScriptText(imported.text);
      setScriptSourceLabel(importedScriptLabel(imported));
      currentSentenceRef.current = 0;
      setCurrentSentence(0);
      setFollowState("PAUSED");
      setMatchSummary("等待识别");
      setStatusMessage(imported.summary);
    } catch (error) {
      setStatusMessage(`导入稿件失败：${String(error)}`);
    }
  }

  function togglePause() {
    lastProcessedAsrRef.current = "";
    alignmentMemoryRef.current = {
      pendingIndex: null,
      pendingCount: 0,
      misses: 0,
    };
    setFollowState((state) => (state === "PAUSED" ? "FOLLOWING" : "PAUSED"));
  }

  function moveSentence(delta: number) {
    seekSentence(currentSentenceRef.current + delta);
  }

  function seekSentence(index: number) {
    alignmentMemoryRef.current = {
      pendingIndex: null,
      pendingCount: 0,
      misses: 0,
    };
    const next = clampSentenceIndex(index, sentences.length);
    currentSentenceRef.current = next;
    setCurrentSentence(next);
  }

  function updateScriptText(text: string) {
    setScriptText(text);
    setScriptSourceLabel("手动输入");
  }

  return (
    <main className="app-shell">
      <header className="top-bar">
        <div>
          <h1>语音辅助提词器</h1>
          <p>{statusMessage}</p>
        </div>

        <div className="device-controls">
          <label>
            音频输入
            <select
              value={selectedDeviceId}
              onChange={(event) => setSelectedDeviceId(event.target.value)}
              disabled={isMonitoring}
            >
              {devices.map((device) => (
                <option key={device.id} value={device.id}>
                  {device.name}
                  {device.isDefault ? "（默认）" : ""}
                </option>
              ))}
            </select>
          </label>

          <div
            className={
              activeBackend?.ready
                ? "recognition-status ready"
                : "recognition-status warning"
            }
          >
            {activeBackend?.ready ? "离线语音识别已就绪" : "离线语音识别未就绪"}
          </div>
          <button type="button" onClick={refreshDevices} disabled={isMonitoring}>
            刷新设备
          </button>
          {isMonitoring ? (
            <button type="button" onClick={stopMonitoring}>
              结束演讲
            </button>
          ) : (
            <button type="button" onClick={startMonitoring}>
              开始演讲
            </button>
          )}
        </div>
      </header>

      <section className="meter-row" aria-label="音频电平">
        <div className="meter">
          <div
            className={clipping ? "meter-fill clipping" : "meter-fill"}
            style={{ width: `${Math.round(level * 100)}%` }}
          />
        </div>
        <span>{Math.round(level * 100)}%</span>
        <span className={clipping ? "clip-warning active" : "clip-warning"}>过载</span>
      </section>

      <section className="workspace">
        <aside className="debug-panel">
          <div className="panel-block">
            <h2>状态</h2>
            <dl>
              <div>
                <dt>跟随状态</dt>
                <dd>{formatFollowState(followState, matchSummary)}</dd>
              </div>
              <div>
                <dt>语音识别</dt>
                <dd>本地离线</dd>
              </div>
              <div>
                <dt>识别状态</dt>
                <dd>{activeBackend?.ready ? "已就绪" : "未安装"}</dd>
              </div>
              <div>
                <dt>当前行</dt>
                <dd>
                  {sentences.length === 0 ? 0 : currentSentence + 1} / {sentences.length}
                </dd>
              </div>
              <div>
                <dt>置信度</dt>
                <dd>{matchSummary}</dd>
              </div>
            </dl>
            <p className="model-detail">
              {activeBackend?.ready
                ? "本地离线语音识别模型已可用"
                : "未找到本地离线语音识别模型"}
            </p>
          </div>

          <div className="panel-block">
            <h2>稿件输入</h2>
            <div className="script-import-row">
              <button type="button" onClick={importScriptFile} disabled={isMonitoring}>
                导入稿件
              </button>
              <span className="script-source-badge">{scriptSourceLabel}</span>
            </div>
            <p className="script-import-formats">支持 TXT / MD / PPTX / DOCX</p>
            <textarea
              value={scriptText}
              disabled={isMonitoring}
              onChange={(event) => {
                setScriptText(event.target.value);
                setScriptSourceLabel("手动输入");
              }}
            />
          </div>

          <div className="panel-block">
            <h2>识别结果</h2>
            <div className="transcript-box">
              <strong>实时：</strong>
              <p>{partialText || "等待语音输入"}</p>
            </div>
            <div className="transcript-box">
              <strong>已确认：</strong>
              <pre>{finalText || "暂无"}</pre>
            </div>
            <div className="transcript-box">
              <strong>ASR 诊断：</strong>
              <pre>{debugMessages.length > 0 ? debugMessages.join("\n") : "暂无"}</pre>
            </div>
          </div>

          <div className="panel-block">
            <h2>输入诊断</h2>
            <div className="diagnostic-actions">
              {isDiagnosing ? (
                <button type="button" onClick={stopInputDiagnostics}>
                  停止诊断
                </button>
              ) : (
                <button
                  type="button"
                  onClick={startInputDiagnostics}
                  disabled={isMonitoring || devices.length === 0}
                >
                  开始诊断
                </button>
              )}
              <button type="button" onClick={refreshDevices} disabled={isMonitoring}>
                刷新设备
              </button>
            </div>
            <div className="diagnostic-device-list">
              {devices.length === 0 ? (
                <p className="placeholder">没有找到音频输入设备</p>
              ) : (
                devices.map((device) => {
                  const diagnostic = diagnosticLevels[device.id];
                  const diagnosticLevel = diagnostic?.level ?? 0;
                  return (
                    <div className="diagnostic-device" key={device.id}>
                      <div className="diagnostic-device-heading">
                        <span>{device.name}</span>
                        <strong>{Math.round(diagnosticLevel * 100)}%</strong>
                      </div>
                      <div className="diagnostic-meter">
                        <div
                          className={
                            diagnostic?.clipping
                              ? "diagnostic-meter-fill clipping"
                              : "diagnostic-meter-fill"
                          }
                          style={{ width: `${Math.round(diagnosticLevel * 100)}%` }}
                        />
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          </div>
        </aside>

        <section className={isDisplaySettingsOpen ? "script-panel settings-open" : "script-panel"}>
          <div className="script-panel-toolbar">
            <div className="script-panel-title">
              <h2>提示词内容</h2>
              <span>
                {sentences.length} 行 · {scriptSourceLabel}
              </span>
            </div>
            <div className="script-panel-actions">
              <label className="output-display-picker">
                <span>输出屏幕</span>
                <select
                  value={captionDisplaySettings.targetDisplayId ?? ""}
                  onChange={(event) =>
                    updateCaptionDisplaySettings({
                      targetDisplayId: event.target.value || null,
                    })
                  }
                  disabled={isMonitoring}
                >
                  <option value="">自动选择</option>
                  {displays.map((display) => (
                    <option key={display.id} value={display.id}>
                      {displayLabel(display)}
                    </option>
                  ))}
                </select>
              </label>
              <button
                type="button"
                onClick={() => setIsDisplaySettingsOpen((value) => !value)}
              >
                显示设置
              </button>
              <button
                type="button"
                onClick={() => void refreshDisplays()}
                disabled={isMonitoring}
              >
                刷新屏幕
              </button>
              <button
                type="button"
                onClick={() => setIsEditingScript((value) => !value)}
                disabled={isMonitoring}
              >
                {isEditingScript ? "预览" : "编辑"}
              </button>
            </div>
          </div>

          {isDisplaySettingsOpen ? (
            <div className="display-settings-panel">
              <div className="display-settings-row">
                <label>
                  <span>水平镜像</span>
                  <input
                    type="checkbox"
                    checked={captionDisplaySettings.mirrorX}
                    onChange={(event) =>
                      updateCaptionDisplaySettings({ mirrorX: event.target.checked })
                    }
                  />
                </label>
                <label>
                  <span>上下翻转</span>
                  <input
                    type="checkbox"
                    checked={captionDisplaySettings.flipY}
                    onChange={(event) =>
                      updateCaptionDisplaySettings({ flipY: event.target.checked })
                    }
                  />
                </label>
                <label>
                  <span>反向滚动</span>
                  <input
                    type="checkbox"
                    checked={captionDisplaySettings.reverseScroll}
                    onChange={(event) =>
                      updateCaptionDisplaySettings({ reverseScroll: event.target.checked })
                    }
                  />
                </label>
              </div>

              <div className="display-settings-row">
                <label>
                  <span>字号</span>
                  <input
                    type="range"
                    min={CAPTION_FONT_SIZE_MIN}
                    max={CAPTION_FONT_SIZE_MAX}
                    value={captionDisplaySettings.fontSize}
                    onChange={(event) =>
                      updateCaptionDisplaySettings({
                        fontSize: Number(event.target.value),
                      })
                    }
                  />
                  <strong>{captionDisplaySettings.fontSize}px</strong>
                </label>
              </div>

              <div className="display-settings-row">
                <label>
                  <span>行距</span>
                  <input
                    type="range"
                    min={CAPTION_LINE_HEIGHT_MIN}
                    max={CAPTION_LINE_HEIGHT_MAX}
                    step="0.05"
                    value={captionDisplaySettings.lineHeight}
                    onChange={(event) =>
                      updateCaptionDisplaySettings({
                        lineHeight: Number(event.target.value),
                      })
                    }
                  />
                  <strong>{captionDisplaySettings.lineHeight.toFixed(2)}</strong>
                </label>
              </div>

              <div className="display-settings-row">
                <label>
                  <span>字幕宽度</span>
                  <input
                    type="range"
                    min={CAPTION_CONTENT_WIDTH_MIN}
                    max={CAPTION_CONTENT_WIDTH_MAX}
                    value={captionDisplaySettings.contentWidth}
                    onChange={(event) =>
                      updateCaptionDisplaySettings({
                        contentWidth: Number(event.target.value),
                      })
                    }
                  />
                  <strong>{captionDisplaySettings.contentWidth}%</strong>
                </label>
              </div>
              <div className="display-settings-hint">
                当前屏幕：{selectedDisplay ? displayLabel(selectedDisplay) : "自动选择"}
              </div>
            </div>
          ) : null}

          {isEditingScript ? (
            <textarea
              className="script-editor"
              style={captionPreviewStyle}
              value={scriptText}
              disabled={isMonitoring}
              onChange={(event) => updateScriptText(event.target.value)}
            />
          ) : (
            <div
              className="script-viewer"
              style={captionPreviewStyle}
              ref={scriptViewerRef}
              onDoubleClick={() => {
                if (!isMonitoring) {
                  setIsEditingScript(true);
                }
              }}
            >
              {controlDisplaySentences.map(({ sentence, index }) => (
                <p
                  key={sentence.id}
                  data-sentence-index={index}
                  className={
                    index === currentSentence ? "script-sentence active" : "script-sentence"
                  }
                >
                  <span className="script-sentence-text">{sentence.text}</span>
                </p>
              ))}
            </div>
          )}
        </section>
      </section>

      <footer className="control-bar">
        <span className="control-status">
          当前行 {sentences.length === 0 ? 0 : currentSentence + 1} / {sentences.length}
        </span>
        <label className="sentence-scrubber">
          <input
            type="range"
            aria-label="调整当前字幕行"
            min="0"
            max={Math.max(0, sentences.length - 1)}
            value={sentences.length === 0 ? 0 : currentSentence}
            disabled={sentences.length <= 1}
            onChange={(event) => seekSentence(Number(event.target.value))}
          />
        </label>
        <div className="control-actions">
          <button type="button" onClick={togglePause}>
            {followState === "PAUSED" ? "继续跟随" : "暂停跟随"}
          </button>
          <button type="button" onClick={() => moveSentence(-1)}>
            上一行
          </button>
          <button type="button" onClick={() => moveSentence(1)}>
            下一行
          </button>
        </div>
      </footer>
    </main>
  );
}

function CaptionWindow() {
  const [state, setState] = useState<CaptionState>({
    lines: splitSentences(sampleScript),
    currentIndex: 0,
    followState: "PAUSED",
    matchSummary: "等待识别",
    displaySettings: defaultCaptionDisplaySettings,
  });
  const captionViewerRef = useRef<HTMLDivElement | null>(null);
  const captionFocusOffsetPx = getCaptionFocusOffsetPx(state.displaySettings);

  useCenteredActiveScroll(
    captionViewerRef,
    state.currentIndex,
    "data-caption-index",
    115,
    captionFocusOffsetPx,
    false,
  );
  const captionWindowStyle = {
    "--caption-font-size": `${state.displaySettings.fontSize}px`,
    "--caption-line-height": `${state.displaySettings.lineHeight}`,
    "--caption-content-width": `${state.displaySettings.contentWidth}%`,
    "--caption-mirror-x": state.displaySettings.mirrorX ? "-1" : "1",
    "--caption-flip-y": state.displaySettings.flipY ? "-1" : "1",
    "--caption-focus-offset": `${captionFocusOffsetPx}px`,
  } as CSSProperties;
  const displayLines = useMemo(
    () =>
      state.displaySettings.reverseScroll
        ? state.lines.map((line, index) => ({ line, index })).reverse()
        : state.lines.map((line, index) => ({ line, index })),
    [state.displaySettings.reverseScroll, state.lines],
  );

  useEffect(() => {
    void sendFrontendDebug(
      `caption mounted href=${window.location.href} lines=${state.lines.length}`,
    );

    const statePromise = listen<CaptionState>(CAPTION_STATE_EVENT, (event) => {
      void sendFrontendDebug(
        `caption received state lines=${event.payload.lines.length} current=${event.payload.currentIndex}`,
      );
      setState({
        ...event.payload,
        currentIndex: clampSentenceIndex(event.payload.currentIndex, event.payload.lines.length),
      });
    });

    void emitTo("main", CAPTION_READY_EVENT);

    return () => {
      void statePromise.then((unlisten) => unlisten());
    };
  }, []);

  function captionLineClass(index: number): string {
    if (index === state.currentIndex) return "caption-line active";
    if (index === state.currentIndex - 1 || index === state.currentIndex + 1) {
      return "caption-line adjacent";
    }
    const lookahead = index - state.currentIndex;
    if (lookahead >= 2 && lookahead <= 3) {
      return `caption-line next next-${lookahead}`;
    }
    return "caption-line";
  }

  function closeCaptionWindow() {
    void invoke("close_caption_window");
  }

  return (
    <main className="caption-window" style={captionWindowStyle}>
      <button
        type="button"
        className="caption-close-button"
        aria-label="关闭字幕窗口"
        onClick={closeCaptionWindow}
      >
        ×
      </button>
      <div className="caption-vignette" />
      <div className="caption-center-band" />
      <div className="caption-viewer" ref={captionViewerRef}>
        <div className="caption-text-layer">
          {displayLines.map(({ line, index }) => (
            <p
              key={line.id}
              data-caption-index={index}
              className={captionLineClass(index)}
            >
              <span className="caption-line-text">{line.text}</span>
            </p>
          ))}
        </div>
      </div>
    </main>
  );
}

type RenderErrorBoundaryProps = {
  children: ReactNode;
};

type RenderErrorBoundaryState = {
  message: string | null;
};

class RenderErrorBoundary extends Component<RenderErrorBoundaryProps, RenderErrorBoundaryState> {
  state: RenderErrorBoundaryState = {
    message: null,
  };

  static getDerivedStateFromError(error: unknown): RenderErrorBoundaryState {
    return {
      message: error instanceof Error ? error.message : String(error),
    };
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    console.error("Prompter render failed", error, info.componentStack);
  }

  render() {
    if (this.state.message) {
      return (
        <main className="render-error">
          <h1>界面加载失败</h1>
          <p>{this.state.message}</p>
        </main>
      );
    }

    return this.props.children;
  }
}

function isCaptionView() {
  const search = new URLSearchParams(window.location.search);
  return (
    getCurrentWebviewWindow().label === CAPTION_WINDOW_LABEL ||
    search.get("view") === CAPTION_WINDOW_LABEL
  );
}

async function sendFrontendDebug(message: string) {
  try {
    await invoke("frontend_debug", { message });
  } catch (error) {
    console.error("frontend_debug failed", error);
  }
}

function App() {
  useEffect(() => {
    void sendFrontendDebug(
      `app mounted label=${getCurrentWebviewWindow().label} href=${window.location.href} caption=${isCaptionView()}`,
    );
  }, []);

  return (
    <RenderErrorBoundary>
      {isCaptionView() ? <CaptionWindow /> : <ControlWindow />}
    </RenderErrorBoundary>
  );
}

export default App;
