import { Activity, BrainCircuit, MessageCircle, Settings } from "lucide-react";
import clsx from "clsx";
import type { Mode } from "../types";
import { VersionPanel } from "./VersionPanel";

interface Props {
  mode: Mode;
  running: boolean;
  onModeChange: (mode: Mode) => void;
}

const items = [
  { mode: "comments" as const, label: "评论爬取", icon: MessageCircle },
  { mode: "dynamics" as const, label: "动态爬取", icon: Activity },
  { mode: "analysis" as const, label: "舆论分析", icon: BrainCircuit },
  { mode: "settings" as const, label: "界面设置", icon: Settings }
];

export function SideNav({ mode, running, onModeChange }: Props) {
  return (
    <aside className="side-nav">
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
