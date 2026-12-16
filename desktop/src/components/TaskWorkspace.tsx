import { CSSProperties, Dispatch, SetStateAction } from "react";
import clsx from "clsx";
import { AlertTriangle, Globe, ImagePlus, KeyRound, LogOut, RotateCcw, ShieldCheck, UserRoundCheck } from "lucide-react";
import { toast } from "sonner";
import { detectCommentPlatform, platformLabel, resolveEffectivePlatform } from "../lib/platform";
import { chooseBackground, clearBackground, readBackgroundDataUrl, setBackgroundFromPath } from "../lib/tauri";
import type { DouyinSessionStatus, Mode, PlatformSelection, UIConfig, WordCloudTheme } from "../types";
import type { FormsState } from "../App";

interface Props {
  mode: Mode;
  running: boolean;
  forms: FormsState;
  setForms: Dispatch<SetStateAction<FormsState>>;
  config: UIConfig;
  setConfig: Dispatch<SetStateAction<UIConfig>>;
  setBackgroundDataUrl: Dispatch<SetStateAction<string>>;
  loggedIn: boolean;
  douyinLoggedIn: boolean;
  douyinSessionStatus: DouyinSessionStatus;
  douyinSessionMessage: string;
  onQrLogin: () => void;
  onBilibiliLogout: () => void;
  onOpenDouyinSession: () => void;
  onDouyinLogout: () => void;
  onLog: (message: string) => void;
}

const timeOptions = ["不限", "最近1小时", "最近3小时", "最近6小时", "最近12小时", "最近1天", "最近3天", "最近7天"];

function douyinLoginButtonLabel(loggedIn: boolean, status: DouyinSessionStatus): string {
  switch (status) {
    case "awaiting_verification":
      return "抖音等待验证";
    case "opening":
      return "抖音启动中...";
    case "awaiting_login":
      return "打开抖音窗口";
    case "error":
      return "抖音异常 · 重试";
    case "ready":
      return "抖音已登录";
    case "closed":
      return loggedIn ? "抖音已登录" : "抖音登录";
  }
}

export function TaskWorkspace({
  mode,
  running,
  forms,
  setForms,
  config,
  setConfig,
  setBackgroundDataUrl,
  loggedIn,
  douyinLoggedIn,
  douyinSessionStatus,
  douyinSessionMessage,
  onQrLogin,
  onBilibiliLogout,
  onOpenDouyinSession,
  onDouyinLogout,
  onLog
}: Props) {
  const patch = (data: Partial<FormsState>) => setForms((prev) => ({ ...prev, ...data }));
  const backgroundPercent = Math.max(0, Math.min(100, Math.round(config.background_opacity * 100)));

  async function handleChooseBackground() {
    try {
      const path = await chooseBackground();
      if (!path) return;
      const nextConfig = await setBackgroundFromPath(path);
      const dataUrl = await readBackgroundDataUrl(nextConfig.background_path);
      await preloadImage(dataUrl);
      setBackgroundDataUrl(dataUrl);
      setConfig(nextConfig);
      toast.success("背景已应用");
      onLog("背景图已复制到安装目录并成功应用");
    } catch (error) {
      const message = `设置背景失败：${String(error)}`;
      toast.error(message);
      onLog(message);
      try {
        const fallbackConfig = await clearBackground();
        setBackgroundDataUrl("");
        setConfig(fallbackConfig);
      } catch {
        // Keep the previous in-memory config if cleanup also fails.
      }
    }
  }

  async function handleClearBackground() {
    try {
      const nextConfig = await clearBackground();
      setBackgroundDataUrl("");
      setConfig(nextConfig);
      toast.success("已恢复默认背景");
      onLog("已恢复默认背景");
    } catch (error) {
      const message = `恢复默认背景失败：${String(error)}`;
      toast.error(message);
      onLog(message);
    }
  }

  if (mode === "settings") {
    return (
      <section className="workspace">
        <PanelTitle title="界面设置" subtitle="背景、主题和玻璃层级" />
        <div className="settings-grid">
          <label className="field">
            <span>主题</span>
            <select value={config.theme} onChange={(event) => setConfig((c) => ({ ...c, theme: event.target.value as UIConfig["theme"] }))}>
              <option value="light">浅色</option>
              <option value="dark">暗色</option>
            </select>
          </label>
          <label className="field">
            <span>词云风格</span>
            <select
              value={config.word_cloud_theme}
              onChange={(event) =>
                setConfig((c) => ({
                  ...c,
                  word_cloud_theme: event.target.value as WordCloudTheme,
                }))
              }
            >
              <option value="auto">跟随界面主题</option>
              <option value="light">亮色经典（SimHei）</option>
              <option value="dark">暗色全横排（DengXian）</option>
            </select>
          </label>
          <label className="field">
            <span>背景透明度 {backgroundPercent}%</span>
            <input
              className="range-control"
              type="range"
              min={0}
              max={100}
              value={backgroundPercent}
              style={{ "--range-percent": `${backgroundPercent}%` } as CSSProperties}
              onChange={(event) => setConfig((c) => ({ ...c, background_opacity: Number(event.target.value) / 100 }))}
            />
          </label>
          <label className="check-row">
            <input type="checkbox" checked={config.background_blur} onChange={(event) => setConfig((c) => ({ ...c, background_blur: event.target.checked }))} />
            <span>背景模糊</span>
          </label>
          <div className="settings-actions">
            <button className="accent-button settings-action-button" onClick={handleChooseBackground}>
              <ImagePlus size={18} />
              <span>选择背景</span>
            </button>
            <button className="ghost-button settings-action-button" onClick={handleClearBackground}>
              <RotateCcw size={18} />
              <span>恢复默认</span>
            </button>
          </div>
        </div>
      </section>
    );
  }

  if (mode === "dynamics") {
    return (
      <section className="workspace">
        <PanelTitle title="动态爬取" subtitle="用户空间可未登录尝试，关注流需要扫码登录" />
        <div className="form-grid">
          <label className="field wide">
            <span>用户 / 空间</span>
            <input
              value={forms.dynamicTarget}
              onChange={(event) => patch({ dynamicTarget: event.target.value })}
              placeholder="用户 UID / space.bilibili.com/xxx；留空则爬关注页动态流"
            />
          </label>
          <label className="field wide">
            <span>关键词</span>
            <input value={forms.keyword} onChange={(event) => patch({ keyword: event.target.value })} placeholder="按关键词筛选动态内容，留空不过滤" />
          </label>
          <label className="field">
            <span>时间范围</span>
            <select value={forms.timeRange} onChange={(event) => patch({ timeRange: event.target.value })}>
              {timeOptions.map((item) => (
                <option key={item}>{item}</option>
              ))}
            </select>
          </label>
          <label className="field">
            <span>最大页数</span>
            <input
              type="text"
              inputMode="numeric"
              pattern="[0-9]*"
              value={forms.dynamicPages}
              onChange={(event) => patch({ dynamicPages: event.target.value.replace(/\D/g, "") })}
            />
          </label>
        </div>
      </section>
    );
  }

  const detectedPlatform = detectCommentPlatform(forms.commentTarget);
  const effectivePlatform = resolveEffectivePlatform(forms.commentPlatform, forms.commentTarget);
  const hasPlatformMismatch =
    forms.commentPlatform !== "auto" &&
    detectedPlatform !== null &&
    detectedPlatform !== forms.commentPlatform;

  const isDouyinReady =
    (douyinLoggedIn || douyinSessionStatus === "ready") &&
    douyinSessionStatus !== "awaiting_verification" &&
    douyinSessionStatus !== "error";

  const douyinButton = (
    <button
      type="button"
      className={clsx(
        "douyin-session-button comment-login-button",
        douyinSessionStatus === "awaiting_verification" && "warning",
        douyinSessionStatus === "error" && "error",
        isDouyinReady && "ready"
      )}
      disabled={douyinSessionStatus === "opening"}
      title={
        douyinLoggedIn || douyinSessionStatus === "ready"
          ? "点击打开或聚焦抖音网页会话窗口"
          : "打开抖音网页登录窗口"
      }
      onClick={onOpenDouyinSession}
    >
      {douyinLoggedIn || douyinSessionStatus === "ready" || douyinSessionStatus === "awaiting_verification" ? (
        <ShieldCheck size={17} />
      ) : (
        <Globe size={17} />
      )}
      <span>{douyinLoginButtonLabel(douyinLoggedIn, douyinSessionStatus)}</span>
    </button>
  );

  return (
    <section className="workspace">
      <div className="comment-login-bar">
        {!loggedIn ? (
          <button type="button" className="login-button comment-login-button" onClick={onQrLogin}>
            <KeyRound size={17} />
            <span>B 站扫码登录</span>
          </button>
        ) : (
          <div className="comment-login-group">
            <div className="comment-login-status ready" role="status">
              <UserRoundCheck size={17} />
              <span>B 站已登录</span>
            </div>
            <button
              type="button"
              className="comment-logout-button"
              disabled={running}
              title="退出 B 站登录（清除本地登录态）"
              aria-label="退出 B 站登录"
              onClick={onBilibiliLogout}
            >
              <LogOut size={15} />
            </button>
          </div>
        )}
        {isDouyinReady ? (
          <div className="comment-login-group">
            {douyinButton}
            <button
              type="button"
              className="comment-logout-button"
              disabled={running}
              title="退出抖音登录（清除本地会话）"
              aria-label="退出抖音登录"
              onClick={onDouyinLogout}
            >
              <LogOut size={15} />
            </button>
          </div>
        ) : (
          douyinButton
        )}
      </div>
      {douyinSessionStatus === "awaiting_verification" ? (
        <div className="session-alert-banner" role="status">
          <AlertTriangle size={18} />
          <span>{douyinSessionMessage || "抖音需要安全验证，请在打开的抖音窗口中完成验证后继续。"}</span>
          <button type="button" className="ghost-button session-alert-button" onClick={onOpenDouyinSession}>
            打开抖音窗口
          </button>
        </div>
      ) : null}
      <div className="form-grid comments-form-grid">
        <label className="field wide">
          <span>链接 / ID / 分享文案</span>
          <input
            value={forms.commentTarget}
            onChange={(event) => patch({ commentTarget: event.target.value })}
            placeholder={
              forms.commentPlatform === "douyin"
                ? "粘贴抖音视频链接、v.douyin.com 短链、分享文案或 15~20 位视频 ID"
                : "B 站 BV/AV/动态/专栏，或抖音视频链接 / v.douyin.com 短链 / 分享文案"
            }
          />
        </label>
        <label className="field">
          <span className="field-label-row">
            <span>目标平台</span>
            {forms.commentPlatform === "auto" ? (
              <span className={clsx("platform-badge", detectedPlatform ?? "default")}>
                {detectedPlatform ? `已识别：${platformLabel(detectedPlatform)}` : "自动识别"}
              </span>
            ) : null}
          </span>
          <select
            value={forms.commentPlatform}
            onChange={(event) => patch({ commentPlatform: event.target.value as PlatformSelection })}
          >
            <option value="auto">自动识别</option>
            <option value="bilibili">B 站</option>
            <option value="douyin">抖音</option>
          </select>
          {hasPlatformMismatch && detectedPlatform ? (
            <small className="field-hint warning">
              当前输入看起来属于 {platformLabel(detectedPlatform)}，将按所选平台提交
            </small>
          ) : null}
        </label>
        <label className="field">
          <span>最大页数</span>
          <input
            type="text"
            inputMode="numeric"
            pattern="[0-9]*"
            value={forms.commentPages}
            onChange={(event) => patch({ commentPages: event.target.value.replace(/\D/g, "") })}
          />
        </label>
        {effectivePlatform === "douyin" ? (
          <label className="field">
            <span>排序模式</span>
            <input
              value="平台默认排序"
              readOnly
              disabled
              aria-readonly="true"
              title="抖音网页版评论暂不支持按时间或热度切换"
            />
            <small className="field-hint">抖音评论暂不支持切换时间/热度，按平台默认排序抓取</small>
          </label>
        ) : (
          <label className="field">
            <span>排序模式</span>
            <select value={forms.sortMode} onChange={(event) => patch({ sortMode: event.target.value as FormsState["sortMode"] })}>
              <option value="time">按时间</option>
              <option value="hot">按热度</option>
            </select>
          </label>
        )}
        <label className="check-row">
          <input type="checkbox" checked={forms.includeReplies} onChange={(event) => patch({ includeReplies: event.target.checked })} />
          <span>包含子评论 / 回复</span>
        </label>
      </div>
    </section>
  );
}

function preloadImage(src: string): Promise<void> {
  return new Promise((resolve, reject) => {
    if (!src) {
      reject(new Error("背景图片路径为空"));
      return;
    }
    const image = new Image();
    image.onload = () => resolve();
    image.onerror = () => reject(new Error("背景图片复制成功，但 WebView 无法加载该图片"));
    image.src = src;
  });
}

function PanelTitle({ title, subtitle }: { title: string; subtitle: string }) {
  return (
    <div className="panel-title">
      <h2>{title}</h2>
      <p>{subtitle}</p>
    </div>
  );
}
