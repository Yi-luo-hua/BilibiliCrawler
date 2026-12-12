import { Activity, BrainCircuit, Globe, KeyRound, MessageCircle, Settings, ShieldCheck, UserRoundCheck } from "lucide-react";
import clsx from "clsx";
import type { DouyinSessionStatus, Mode } from "../types";
import { VersionPanel } from "./VersionPanel";

interface Props {
  mode: Mode;
  running: boolean;
  loggedIn: boolean;
  douyinLoggedIn: boolean;
  douyinSessionStatus: DouyinSessionStatus;
  onQrLogin: () => void;
  onDouyinLogin: () => void;
  onModeChange: (mode: Mode) => void;
}

const items = [
  { mode: "comments" as const, label: "评论爬取", icon: MessageCircle },
  { mode: "dynamics" as const, label: "动态爬取", icon: Activity },
  { mode: "analysis" as const, label: "舆论分析", icon: BrainCircuit },
  { mode: "settings" as const, label: "界面设置", icon: Settings }
];

function douyinStatusLabel(loggedIn: boolean, status: DouyinSessionStatus): string {
  switch (status) {
    case "awaiting_verification":
      return "抖音等待验证";
    case "opening":
      return "抖音启动中";
    case "awaiting_login":
      return "抖音待登录";
    case "ready":
      return loggedIn ? "抖音已登录" : "抖音窗口已开";
    case "error":
      return "抖音状态异常";
    case "closed":
      return loggedIn ? "抖音已登录" : "抖音未登录";
  }
}

function douyinButtonLabel(loggedIn: boolean, status: DouyinSessionStatus): string {
  if (status === "awaiting_verification") return "等待验证";
  if (loggedIn || status === "ready" || status === "awaiting_login" || status === "opening") {
    return "打开抖音窗口";
  }
  return "抖音登录";
}

export function SideNav({
  mode,
  running,
  loggedIn,
  douyinLoggedIn,
  douyinSessionStatus,
  onQrLogin,
  onDouyinLogin,
  onModeChange
}: Props) {
  return (
    <aside className="side-nav">
      <div className="account-stack">
        <div className="account-block">
          <div className={clsx("account-pill", loggedIn && "ready")}>
            <UserRoundCheck size={18} />
            <span>{loggedIn ? "B 站已登录" : "B 站未登录"}</span>
          </div>
          {!loggedIn ? (
            <button className="login-button side-login-button" onClick={onQrLogin}>
              <KeyRound size={17} />
              <span>扫码登录</span>
            </button>
          ) : null}
        </div>
        <div className="account-block douyin-account-block">
          <div
            className={clsx(
              "account-pill",
              douyinSessionStatus === "awaiting_verification" && "warning",
              douyinSessionStatus === "error" && "error",
              (douyinLoggedIn || douyinSessionStatus === "ready") &&
                douyinSessionStatus !== "awaiting_verification" &&
                douyinSessionStatus !== "error" &&
                "ready"
            )}
          >
            <ShieldCheck size={18} />
            <span>{douyinStatusLabel(douyinLoggedIn, douyinSessionStatus)}</span>
          </div>
          <button
            type="button"
            className={clsx(
              "douyin-session-button side-login-button",
              douyinSessionStatus === "awaiting_verification" && "warning"
            )}
            disabled={douyinSessionStatus === "opening"}
            onClick={onDouyinLogin}
          >
            <Globe size={17} />
            <span>{douyinButtonLabel(douyinLoggedIn, douyinSessionStatus)}</span>
          </button>
        </div>
      </div>
      <nav>
        {items.map((item) => {
          const Icon = item.icon;
          return (
            <button key={item.mode} className={clsx("nav-item", mode === item.mode && "active")} disabled={running && item.mode !== mode} onClick={() => onModeChange(item.mode)}>
              <Icon size={20} />
              <span>{item.label}</span>
            </button>
          );
        })}
      </nav>
      <VersionPanel running={running} />
    </aside>
  );
}
