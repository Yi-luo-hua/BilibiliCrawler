import { useEffect, useMemo, useReducer, useRef, useState } from "react";
import { toast } from "sonner";
import {
  BarChart3,
  Clock3,
  Loader2,
  MessageCircle,
  Radio,
  UserRoundCheck,
} from "lucide-react";
import logo from "./assets/app_logo.png";
import { AnalysisResultScreen, AnalysisWorkspace } from "./components/AnalysisWorkspace";
import { BackgroundLayer } from "./components/BackgroundLayer";
import { BottomActionBar } from "./components/BottomActionBar";
import { RightPanel } from "./components/RightPanel";
import { SideNav } from "./components/SideNav";
import { TaskWorkspace } from "./components/TaskWorkspace";
import { TitleBar } from "./components/TitleBar";
import {
  DEFAULT_ANALYSIS_CHART_KEYS,
  DEFAULT_WORD_CLOUD_THEME,
  buildAnalysisChartAssets,
  canCombineAnalysisSources,
  getAutoAnalysisSource,
  hasAnalysisChart,
  normalizeAnalysisChartKeys,
  normalizeCustomModules,
  resolveAnalysisPlatform,
  resolveWordCloudTheme,
} from "./lib/analysisCharts";
import { parseDynamicTarget } from "./lib/dynamicTarget";
import {
  getAnalysisReportFilename,
  getCommentCsvFilename,
  resolveEffectivePlatform,
} from "./lib/platform";
import { normalizeQrImageSrc } from "./lib/qr";
import {
  chooseCsvPath,
  chooseSavePath,
  isTauri,
  onSidecarEvent,
  readBackgroundDataUrl,
  readConfig,
  readLlmApiKey,
  rerenderWordCloud,
  sendSidecar,
  sendSidecarWithTimeout,
  writeConfig,
  writeLlmApiKey,
} from "./lib/tauri";
import { initialTaskState, taskReducer } from "./state/taskState";
import type {
  AnalysisResult,
  AnalysisSource,
  DouyinSessionStatus,
  Mode,
  Platform,
  PlatformSelection,
  SidecarBroadcastEvent,
  Stats,
  TaskMode,
  ThemeMode,
  UIConfig,
} from "./types";

const timePresetSeconds: Record<string, number> = {
  不限: 0,
  最近1小时: 3600,
  最近3小时: 10800,
  最近6小时: 21600,
  最近12小时: 43200,
  最近1天: 86400,
  最近3天: 259200,
  最近7天: 604800,
};

export interface FormsState {
  commentTarget: string;
  commentPlatform: PlatformSelection;
  includeReplies: boolean;
  commentPages: string;
  sortMode: "time" | "hot";
  dynamicTarget: string;
  keyword: string;
  timeRange: string;
  dynamicPages: string;
}

const initialForms: FormsState = {
  commentTarget: "",
  commentPlatform: "auto",
  includeReplies: true,
  commentPages: "100",
  sortMode: "time",
  dynamicTarget: "",
  keyword: "",
  timeRange: "不限",
  dynamicPages: "20",
};

export function App() {
  const [mode, setMode] = useState<Mode>("comments");
  const [forms, setForms] = useState<FormsState>(initialForms);
  const [config, setConfig] = useState<UIConfig>({
    theme: "light",
    word_cloud_theme: DEFAULT_WORD_CLOUD_THEME,
    background_path: "",
    background_opacity: 0.22,
    background_blur: true,
    background_mode: "cover",
    background_version: 0,
    llm_base_url: "https://api.openai.com/v1",
    llm_model: "",
    analysis_source: "all",
    analysis_strategy: "sample",
    analysis_sample_size: 300,
    analysis_batch_size: 80,
    analysis_chart_keys: [...DEFAULT_ANALYSIS_CHART_KEYS],
    analysis_custom_modules: [],
  });
  const [logs, setLogs] = useState<string[]>(["桌面壳已就绪，等待任务。"]);
  const [loggedIn, setLoggedIn] = useState(false);
  const [douyinLoggedIn, setDouyinLoggedIn] = useState(false);
  const [douyinSessionStatus, setDouyinSessionStatus] =
    useState<DouyinSessionStatus>("closed");
  const [douyinSessionMessage, setDouyinSessionMessage] = useState("");
  const [commentsPlatform, setCommentsPlatform] =
    useState<Platform>("bilibili");
  const [taskState, dispatchTask] = useReducer(taskReducer, initialTaskState);
  const [statsByMode, setStatsByMode] = useState<Record<string, Stats>>({
    comments: { total: 0, main_comments: 0, replies: 0, total_likes: 0 },
    dynamics: { total: 0 },
    analysis: {},
  });
  const stats = statsByMode[mode] || {};
  const [backgroundDataUrl, setBackgroundDataUrl] = useState("");
  const [qrImage, setQrImage] = useState<string>("");
  const [qrUrl, setQrUrl] = useState<string>("");
  const [showQr, setShowQr] = useState(false);
  const [hasComments, setHasComments] = useState(false);
  const [hasDynamics, setHasDynamics] = useState(false);
  const [latestAnalysisSource, setLatestAnalysisSource] =
    useState<AnalysisSource | null>(null);
  const [analysisResult, setAnalysisResult] = useState<AnalysisResult | null>(
    null,
  );
  const [showAnalysisResult, setShowAnalysisResult] = useState(false);
  const [configLoaded, setConfigLoaded] = useState(false);
  const [llmApiKey, setLlmApiKey] = useState("");
  const lastConfigSave = useRef(JSON.stringify(config));
  const lastApiKeySave = useRef(llmApiKey);
  const rerenderRequestIdRef = useRef(0);
  const prevDouyinStatusRef = useRef<DouyinSessionStatus>("closed");
  const pendingAnalysisThemeRef = useRef<ThemeMode | null>(null);
  const renderedWordCloudRef = useRef<{
    generatedAt: string;
    theme: ThemeMode;
  } | null>(null);
  const effectiveWordCloudTheme = resolveWordCloudTheme(
    config.word_cloud_theme,
    config.theme,
  );
  const analysisGeneratedAt = analysisResult?.meta.generated_at ?? "";
  const hasWordCloudData = Boolean(
    analysisResult &&
      hasAnalysisChart(analysisResult, "word_cloud") &&
      analysisResult.word_counts.length > 0,
  );
  const running =
    taskState.phase === "starting" ||
    taskState.phase === "running" ||
    taskState.phase === "stopping";
  const stopping = taskState.phase === "stopping";

  // A result is delivered through both events and analysis.latest. Open once
  // per analysis, so syncing the same result does not undo a user's dismissal.
  useEffect(() => {
    setShowAnalysisResult(Boolean(analysisResult));
  }, [analysisResult?.meta.generated_at]);

  useEffect(() => {
    let disposed = false;
    Promise.all([readConfig(), readLlmApiKey()])
      .then(([loadedConfig, key]) => {
        if (disposed) return;
        // Restoring saved values must not trigger the autosave effects below.
        lastConfigSave.current = JSON.stringify(loadedConfig);
        lastApiKeySave.current = key;
        setConfig(loadedConfig);
        setLlmApiKey(key);
        setConfigLoaded(true);
        if (loadedConfig.background_path) {
          readBackgroundDataUrl(loadedConfig.background_path)
            .then(setBackgroundDataUrl)
            .catch((error) => pushLog(`恢复背景失败：${String(error)}`));
        }
      })
      .catch((error) => {
        if (disposed) return;
        const message = `读取界面配置失败：${String(error)}`;
        toast.error(message);
        pushLog(message);
        setConfigLoaded(true);
      });
    let cleanup: (() => void) | undefined;
    onSidecarEvent(handleSidecarEvent)
      .then((dispose) => {
        if (disposed) {
          dispose();
          return;
        }
        cleanup = dispose;
        return sendSidecar("session.status");
      })
      .then((response) => {
        if (!response) return;
        if (typeof response.logged_in === "boolean")
          setLoggedIn(response.logged_in);
        if (typeof response.douyin_logged_in === "boolean")
          setDouyinLoggedIn(response.douyin_logged_in);
        const initialDouyinStatus =
          response.douyin_session_status ?? response.status;
        if (initialDouyinStatus) {
          applyDouyinSessionState(
            initialDouyinStatus,
            response.douyin_logged_in,
            response.message,
          );
        }
        if (response.task_running) dispatchTask({ type: "session.running" });
      })
      .catch((error) => pushLog(`连接后端引擎失败：${String(error)}`));
    return () => {
      disposed = true;
      cleanup?.();
    };
  }, []);

  useEffect(() => {
    document.documentElement.dataset.theme = config.theme;
    if (!configLoaded) return;
    const snapshot = JSON.stringify(config);
    if (snapshot === lastConfigSave.current) return;
    const previous = lastConfigSave.current;
    lastConfigSave.current = snapshot;
    writeConfig(config).catch((error) => {
      if (lastConfigSave.current === snapshot) lastConfigSave.current = previous;
      const message = `保存界面配置失败：${String(error)}`;
      toast.error(message);
      pushLog(message);
    });
  }, [config, configLoaded]);

  useEffect(() => {
    if (!configLoaded) return;
    if (llmApiKey === lastApiKeySave.current) return;
    const previous = lastApiKeySave.current;
    lastApiKeySave.current = llmApiKey;
    writeLlmApiKey(llmApiKey).catch((error) => {
      if (lastApiKeySave.current === llmApiKey) lastApiKeySave.current = previous;
      pushLog(`保存 API Key 失败：${String(error)}`);
    });
  }, [llmApiKey, configLoaded]);

  useEffect(() => {
    if (!configLoaded) return;
    if (!hasWordCloudData) {
      renderedWordCloudRef.current = null;
      rerenderRequestIdRef.current += 1;
      return;
    }

    const expectedGeneratedAt = analysisGeneratedAt;
    const currentRendered = renderedWordCloudRef.current;
    if (!currentRendered || currentRendered.generatedAt !== expectedGeneratedAt) {
      const initialTheme =
        pendingAnalysisThemeRef.current ?? effectiveWordCloudTheme;
      pendingAnalysisThemeRef.current = null;
      renderedWordCloudRef.current = {
        generatedAt: expectedGeneratedAt,
        theme: initialTheme,
      };
      if (initialTheme === effectiveWordCloudTheme) {
        return;
      }
    } else if (currentRendered.theme === effectiveWordCloudTheme) {
      rerenderRequestIdRef.current += 1;
      return;
    }

    if (!isTauri()) {
      renderedWordCloudRef.current = {
        generatedAt: expectedGeneratedAt,
        theme: effectiveWordCloudTheme,
      };
      return;
    }

    const requestId = ++rerenderRequestIdRef.current;
    const targetTheme = effectiveWordCloudTheme;

    rerenderWordCloud(config.word_cloud_theme, config.theme)
      .then((updated) => {
        if (requestId !== rerenderRequestIdRef.current || !updated) return;
        renderedWordCloudRef.current = {
          generatedAt: expectedGeneratedAt,
          theme: targetTheme,
        };
        setAnalysisResult((current) => {
          if (
            !current ||
            (current.meta.generated_at ?? "") !== expectedGeneratedAt
          ) {
            return current;
          }
          return updated;
        });
        pushLog(
          `词云图已切换为${targetTheme === "dark" ? "暗色" : "亮色"}风格`,
        );
      })
      .catch((error) => {
        if (requestId !== rerenderRequestIdRef.current) return;
        const message = `重新渲染词云失败：${error instanceof Error ? error.message : String(error)}`;
        toast.error(message);
        pushLog(message);
      });

    return () => {
      if (rerenderRequestIdRef.current === requestId) {
        rerenderRequestIdRef.current += 1;
      }
    };
  }, [
    configLoaded,
    effectiveWordCloudTheme,
    hasWordCloudData,
    analysisGeneratedAt,
  ]);

  const currentHasData =
    mode === "comments"
      ? hasComments
      : mode === "dynamics"
        ? hasDynamics
        : mode === "analysis"
          ? Boolean(analysisResult)
          : false;
  const autoAnalysisSource = getAutoAnalysisSource(
    hasComments,
    hasDynamics,
    latestAnalysisSource,
    commentsPlatform,
  );

  function pushLog(message: string) {
    setLogs((items) => [...items.slice(-300), message]);
  }

  function applyDouyinSessionState(
    status: DouyinSessionStatus,
    isLoggedIn?: boolean,
    message?: string,
    silent = false,
  ) {
    const previousStatus = prevDouyinStatusRef.current;
    prevDouyinStatusRef.current = status;
    setDouyinSessionStatus(status);
    if (typeof isLoggedIn === "boolean") {
      setDouyinLoggedIn(isLoggedIn);
    }
    if (status === "awaiting_verification") {
      const warningText =
        message || "抖音需要安全验证，请在打开的抖音窗口中完成验证后继续。";
      setDouyinSessionMessage(warningText);
      if (previousStatus !== "awaiting_verification") {
        toast.warning(warningText);
        pushLog(`抖音会话：${warningText}`);
      }
      return;
    }
    setDouyinSessionMessage(message || "");
    if (status === "ready" && previousStatus !== "ready" && isLoggedIn) {
      if (silent) {
        pushLog("已自动恢复抖音登录态");
      } else {
        toast.success(message || "抖音登录态已就绪");
      }
    } else if (status === "error" && previousStatus !== "error") {
      const errText = message || "抖音会话窗口出现错误";
      toast.error(errText);
      pushLog(`抖音会话错误：${errText}`);
    }
  }

  function handleSidecarEvent(event: SidecarBroadcastEvent) {
    switch (event.event) {
      case "ready":
        pushLog("后端引擎已连接");
        break;
      case "log":
        if (event.message) pushLog(event.message);
        break;
      case "progress":
        if (event.status) {
          dispatchTask({
            type: "progress",
            status: event.status,
            mode: event.mode,
            percent: event.percent,
          });
        }
        break;
      case "analysis.progress":
        dispatchTask({
          type: "analysis.progress",
          message: event.message,
          percent: event.percent,
        });
        break;
      case "analysis.result":
        if (event.result) {
          setAnalysisResult(event.result);
          setStatsByMode((prev) => ({
            ...prev,
            analysis: event.result!.overview || {},
          }));
        }
        break;
      case "partial":
      case "stats":
        if (event.event === "partial") {
          if (event.mode === "comments") {
            setHasComments(Boolean(event.count));
            if (event.platform) setCommentsPlatform(event.platform);
          }
          if (event.mode === "dynamics") setHasDynamics(Boolean(event.count));
          if (event.count && (event.mode === "comments" || event.mode === "dynamics")) {
            setLatestAnalysisSource(event.mode);
          }
          pushLog(`已保留 ${event.count ?? 0} 条部分数据，可导出或分析；抓取结果不完整。`);
        }
        setStatsByMode((prev) => ({
          ...prev,
          [event.mode || "comments"]: event.stats || {},
        }));
        break;
      case "finished":
        if (!event.mode) break;
        dispatchTask({
          type: "finished",
          mode: event.mode,
          count: event.count ?? 0,
        });
        if (event.mode === "comments") {
          setHasComments(Boolean(event.count));
          if (event.platform) setCommentsPlatform(event.platform);
          if (event.count) setLatestAnalysisSource("comments");
        }
        if (event.mode === "dynamics") {
          setHasDynamics(Boolean(event.count));
          if (event.count) setLatestAnalysisSource("dynamics");
        }
        if (event.mode === "analysis") {
          if (event.result) {
            setAnalysisResult(event.result);
            setStatsByMode((prev) => ({
              ...prev,
              analysis: event.result!.overview || {},
            }));
          }
          if (event.stats)
            setStatsByMode((prev) => ({
              ...prev,
              analysis: event.stats || {},
            }));
          sendSidecar("analysis.latest")
            .then((response) => {
              if (!response.result) return;
              setAnalysisResult(response.result);
              setStatsByMode((prev) => ({
                ...prev,
                analysis: response.result!.overview || {},
              }));
            })
            .catch((error) => {
              const message = `读取分析结果失败：${String(error)}`;
              toast.error(message);
              pushLog(message);
            });
        }
        toast.success(`任务完成，获取 ${event.count ?? 0} 条数据`);
        break;
      case "cancelled":
        dispatchTask({ type: "cancelled", mode: event.mode });
        pushLog(event.message || "任务已停止");
        toast.info(event.mode === "analysis" ? "分析已停止" : "任务已停止");
        break;
      case "error":
        dispatchTask({ type: "failed", mode: event.mode });
        toast.error(event.message || "任务失败");
        if (event.message) pushLog(`错误：${event.message}`);
        break;
      case "qr": {
        const src = normalizeQrImageSrc(event.image);
        const url = typeof event.url === "string" ? event.url.trim() : "";
        if (src || url) {
          setQrImage(src);
          setQrUrl(url);
          setShowQr(true);
        }
        break;
      }
      case "login.success":
        setLoggedIn(true);
        setShowQr(false);
        setQrImage("");
        setQrUrl("");
        if (event.restored) {
          pushLog("已自动恢复 B 站登录态");
        } else {
          toast.success("扫码登录成功");
        }
        break;
      case "douyin.session":
        applyDouyinSessionState(
          event.status,
          event.logged_in,
          event.message,
          event.window_open === false,
        );
        break;
    }
  }

  async function startTask() {
    if (mode === "settings") return;
    const taskMode: TaskMode = mode;
    const resetStartState = () => {
      dispatchTask({ type: "reset", mode: taskMode });
    };
    if (!isTauri()) {
      const message =
        "浏览器预览无法运行后端引擎，请使用 Tauri 桌面窗口启动任务。";
      setLogs([message]);
      resetStartState();
      toast.error(message);
      return;
    }
    const taskName =
      mode === "comments" ? "评论" : mode === "dynamics" ? "动态" : "舆论分析";
    try {
      dispatchTask({ type: "start.requested", mode: taskMode });
      setLogs([
        mode === "analysis"
          ? "正在启动舆论分析..."
          : `正在启动${taskName}爬取...`,
      ]);
      if (mode === "analysis") {
        const analysisSource = getAutoAnalysisSource(
          hasComments,
          hasDynamics,
          latestAnalysisSource,
          commentsPlatform,
        );
        if (!analysisSource) {
          toast.warning("请先完成评论或动态爬取");
          resetStartState();
          return;
        }
        if (!llmApiKey.trim()) {
          toast.warning("请先填写 LLM API Key");
          resetStartState();
          return;
        }
        if (!config.llm_model.trim()) {
          toast.warning("请先填写模型名称");
          resetStartState();
          return;
        }
        pendingAnalysisThemeRef.current = effectiveWordCloudTheme;
        renderedWordCloudRef.current = null;
        rerenderRequestIdRef.current += 1;
        setAnalysisResult(null);
        const analysisPlatform = resolveAnalysisPlatform(
          analysisSource,
          commentsPlatform,
        );
        const customModules = normalizeCustomModules(config.analysis_custom_modules);
        const normalizedChartKeys = normalizeAnalysisChartKeys(
          config.analysis_chart_keys,
          analysisSource,
          customModules.map((item): string => item.id),
          analysisPlatform,
        );
        await sendSidecarWithTimeout("analysis.start", {
          source: analysisSource,
          platform: analysisPlatform,
          strategy: config.analysis_strategy,
          sample_size: config.analysis_sample_size,
          batch_size: config.analysis_batch_size,
          word_cloud_theme: config.word_cloud_theme,
          ui_theme: config.theme,
          chart_keys: normalizedChartKeys,
          // Only the selected definitions travel with the request; the id list
          // above decides which of them actually run.
          custom_modules: customModules.filter((item) =>
            normalizedChartKeys.includes(item.id),
          ),
          llm_config: {
            base_url: config.llm_base_url,
            model: config.llm_model,
            api_key: llmApiKey,
          },
        });
      } else if (mode === "comments") {
        const trimmedTarget = forms.commentTarget.trim();
        if (!trimmedTarget) {
          toast.warning("请输入 B 站视频/动态/专栏或抖音视频链接");
          resetStartState();
          return;
        }
        const effectivePlatform = resolveEffectivePlatform(
          forms.commentPlatform,
          trimmedTarget,
        );
        const maxPages = parsePageCount(forms.commentPages, 100, 1, 1000);
        setHasComments(false);
        setCommentsPlatform(effectivePlatform);
        await sendSidecarWithTimeout("comments.start", {
          input: trimmedTarget,
          platform: effectivePlatform,
          include_replies: forms.includeReplies,
          max_pages: maxPages,
          sort_mode:
            effectivePlatform === "douyin"
              ? 0
              : forms.sortMode === "time"
                ? 3
                : 2,
        });
      } else {
        const uid = parseDynamicTarget(forms.dynamicTarget);
        if (!uid && !loggedIn) {
          resetStartState();
          toast.warning("爬取关注页动态流需要先扫码登录");
          return;
        }
        const seconds = timePresetSeconds[forms.timeRange] || 0;
        const now = Math.floor(Date.now() / 1000);
        const maxPages = parsePageCount(forms.dynamicPages, 20, 1, 100);
        setHasDynamics(false);
        await sendSidecarWithTimeout("dynamics.start", {
          uid,
          keyword: forms.keyword.trim(),
          max_pages: maxPages,
          start_ts: seconds ? now - seconds : 0,
          end_ts: 0,
        });
      }
    } catch (error) {
      if (taskMode === "analysis") {
        pendingAnalysisThemeRef.current = null;
      }
      const message = `启动${taskName}失败：${error instanceof Error ? error.message : String(error)}`;
      dispatchTask({ type: "start.failed", mode: taskMode });
      pushLog(message);
      toast.error(message);
    }
  }

  async function stopTask() {
    if (stopping) return;
    const label = mode === "analysis" ? "分析" : "爬取";
    dispatchTask({ type: "stop.requested" });
    pushLog(`正在停止${label}...`);
    toast.info(`正在停止${label}`);
    try {
      await sendSidecar("task.stop");
    } catch (error) {
      dispatchTask({
        type: "failed",
        mode: mode === "settings" ? undefined : mode,
      });
      const message = `停止${label}失败：${String(error)}`;
      pushLog(message);
      toast.error(message);
    }
  }

  async function exportCsv() {
    if (mode === "settings") return;
    if (mode === "analysis") {
      const reportPlatform =
        analysisResult?.meta.platform ??
        resolveAnalysisPlatform(autoAnalysisSource, commentsPlatform);
      const path = await chooseSavePath(
        getAnalysisReportFilename(reportPlatform),
        [
          { name: "Markdown", extensions: ["md"] },
          { name: "JSON", extensions: ["json"] },
        ],
      );
      if (!path) return;
      const format = path.toLowerCase().endsWith(".json") ? "json" : "markdown";
      const params =
        format === "markdown" && analysisResult
          ? {
              format,
              path,
              chart_assets: await buildAnalysisChartAssets(analysisResult),
            }
          : { format, path };
      await sendSidecar("analysis.export", params);
      toast.success("已发送分析报告导出请求");
      return;
    }
    const path = await chooseCsvPath(
      mode === "comments"
        ? getCommentCsvFilename(commentsPlatform)
        : "bilibili_dynamics.csv",
    );
    if (!path) return;
    await sendSidecar("export.csv", { kind: mode, path });
    toast.success("已发送导出请求");
  }

  async function openQrLogin() {
    setShowQr(true);
    setQrImage("");
    setQrUrl("");
    await sendSidecar("qr.login.start");
  }

  function closeQrLogin() {
    setShowQr(false);
    setQrUrl("");
    sendSidecar("qr.login.cancel").catch(() => undefined);
  }

  async function openDouyinSession() {
    if (!isTauri()) {
      const message = "浏览器预览无法打开抖音窗口，请使用 Tauri 桌面窗口。";
      toast.error(message);
      pushLog(message);
      return;
    }
    try {
      setDouyinSessionStatus((current) =>
        current === "closed" ? "opening" : current,
      );
      const response = await sendSidecarWithTimeout(
        "douyin.session.open",
        {},
        15_000,
      );
      const nextStatus = response.douyin_session_status ?? response.status;
      const nextLoggedIn =
        typeof response.douyin_logged_in === "boolean"
          ? response.douyin_logged_in
          : response.logged_in;
      if (nextStatus) {
        applyDouyinSessionState(nextStatus, nextLoggedIn, response.message);
      } else if (typeof nextLoggedIn === "boolean") {
        setDouyinLoggedIn(nextLoggedIn);
      }
    } catch (error) {
      const message = `打开抖音窗口失败：${error instanceof Error ? error.message : String(error)}`;
      prevDouyinStatusRef.current = "error";
      setDouyinSessionStatus("error");
      setDouyinSessionMessage(message);
      toast.error(message);
      pushLog(message);
    }
  }

  async function logoutBilibili() {
    if (!isTauri()) {
      setLoggedIn(false);
      return;
    }
    try {
      await sendSidecar("session.logout");
      setLoggedIn(false);
      toast.info("已退出 B 站登录");
    } catch (error) {
      const message = `退出 B 站登录失败：${error instanceof Error ? error.message : String(error)}`;
      toast.error(message);
      pushLog(message);
    }
  }

  async function logoutDouyin() {
    if (!isTauri()) {
      applyDouyinSessionState("closed", false, "已退出抖音登录", true);
      return;
    }
    try {
      const response = await sendSidecarWithTimeout(
        "douyin.session.logout",
        {},
        15_000,
      );
      applyDouyinSessionState(
        response.douyin_session_status ?? response.status ?? "closed",
        false,
        response.message ?? "已退出抖音登录",
        true,
      );
      toast.info("已退出抖音登录");
    } catch (error) {
      const message = `退出抖音登录失败：${error instanceof Error ? error.message : String(error)}`;
      toast.error(message);
      pushLog(message);
    }
  }

  const statCards = useMemo(() => {
    if (mode === "comments") {
      return [
        { icon: BarChart3, label: "总评论数", value: stats.total ?? 0 },
        {
          icon: MessageCircle,
          label: "主评论",
          value: stats.main_comments ?? "-",
        },
        { icon: Radio, label: "回复", value: stats.replies ?? "-" },
        {
          icon: Clock3,
          label: "IP属地",
          value: `${stats.ip_locations ?? 0}/${stats.total ?? 0}`,
        },
      ];
    }
    return [
      {
        icon: BarChart3,
        label: mode === "dynamics" ? "动态总数" : "总样本",
        value:
          mode === "analysis" ? (stats.total_records ?? 0) : (stats.total ?? 0),
      },
      {
        icon: MessageCircle,
        label: mode === "analysis" ? "已分析" : "主评论",
        value:
          mode === "analysis"
            ? (stats.analyzed_records ?? "-")
            : (stats.main_comments ?? "-"),
      },
      {
        icon: Radio,
        label: mode === "analysis" ? "风险点" : "回复",
        value:
          mode === "analysis"
            ? (stats.risk_count ?? "-")
            : (stats.replies ?? "-"),
      },
      {
        icon: Clock3,
        label: mode === "analysis" ? "IP属地" : "点赞",
        value:
          mode === "analysis"
            ? `${stats.ip_locations ?? 0}/${(stats.ip_locations ?? 0) + (stats.missing_ip_locations ?? 0)}`
            : (stats.total_likes ?? "-"),
      },
    ];
  }, [mode, stats]);

  return (
    <div className="app-root">
      <BackgroundLayer
        config={config}
        backgroundDataUrl={backgroundDataUrl}
        logo={logo}
      />
      <main className="shell">
        <TitleBar logo={logo} onLog={pushLog} />
        <section className="layout">
          <SideNav
            mode={mode}
            onModeChange={setMode}
            running={running}
          />
          {mode === "analysis" ? (
            <AnalysisWorkspace
              config={config}
              setConfig={setConfig}
              llmApiKey={llmApiKey}
              setLlmApiKey={setLlmApiKey}
              hasComments={hasComments}
              hasDynamics={hasDynamics}
              commentsPlatform={commentsPlatform}
              analysisSource={autoAnalysisSource}
              onSelectAnalysisSource={(next) => {
                if (
                  next === "all" &&
                  !canCombineAnalysisSources(
                    hasComments,
                    hasDynamics,
                    commentsPlatform,
                  )
                ) {
                  return;
                }
                setLatestAnalysisSource(next);
              }}
              analysisResult={analysisResult}
              onOpenResult={() => setShowAnalysisResult(true)}
              analysisStats={statsByMode.analysis}
            />
          ) : (
            <TaskWorkspace
              mode={mode}
              running={running}
              forms={forms}
              setForms={setForms}
              config={config}
              setConfig={setConfig}
              setBackgroundDataUrl={setBackgroundDataUrl}
              loggedIn={loggedIn}
              douyinLoggedIn={douyinLoggedIn}
              douyinSessionStatus={douyinSessionStatus}
              douyinSessionMessage={douyinSessionMessage}
              onQrLogin={openQrLogin}
              onBilibiliLogout={logoutBilibili}
              onOpenDouyinSession={openDouyinSession}
              onDouyinLogout={logoutDouyin}
              onLog={pushLog}
            />
          )}
          <RightPanel
            summary={taskState.summary}
            running={running}
            loggedIn={loggedIn}
            douyinLoggedIn={douyinLoggedIn}
            douyinSessionStatus={douyinSessionStatus}
            logs={logs}
            statCards={statCards}
            progressPercent={taskState.progressPercent}
            progressStatus={taskState.progressStatus}
          />
        </section>
        <BottomActionBar
          mode={mode}
          running={running}
          stopping={stopping}
          canExport={currentHasData}
          onStart={startTask}
          onStop={stopTask}
          onExport={exportCsv}
        />
      </main>
      {showAnalysisResult && analysisResult ? (
        <AnalysisResultScreen result={analysisResult} onClose={() => setShowAnalysisResult(false)} />
      ) : null}
      {showQr && (
        <div className="modal-backdrop" onClick={closeQrLogin}>
          <div
            className="qr-modal"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="modal-heading">
              <UserRoundCheck size={22} />
              <div>
                <strong>扫码登录</strong>
                <span>关注页动态流需要登录态</span>
              </div>
            </div>
            {qrImage ? (
              <img src={qrImage} alt="Bilibili 登录二维码" title={qrUrl || undefined} />
            ) : qrUrl ? (
              <div className="qr-url-fallback">
                <span>请使用 Bilibili 客户端扫码或访问以下登录链接：</span>
                <code>{qrUrl}</code>
              </div>
            ) : (
              <Loader2 className="spin" size={54} />
            )}
            <button className="ghost-button" onClick={closeQrLogin}>
              关闭
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

function parsePageCount(
  raw: string,
  fallback: number,
  min: number,
  max: number,
): number {
  const parsed = Number.parseInt(raw, 10);
  if (!Number.isFinite(parsed)) return fallback;
  return Math.max(min, Math.min(max, parsed));
}
