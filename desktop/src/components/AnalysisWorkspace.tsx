import { useEffect, useMemo, useRef, useState, type Dispatch, type ReactNode, type SetStateAction } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { toast } from "sonner";
import { isTauri } from "../lib/tauri";
import { AlertTriangle, BrainCircuit, Database, FileText, Gauge, MapPinned, Maximize2, Tags, X } from "lucide-react";
import {
  Bar,
  BarChart,
  CartesianGrid,
  Cell,
  Line,
  LineChart,
  Pie,
  PieChart,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
  type YAxisTickContentProps
} from "recharts";
import {
  analysisChartOptions,
  analysisSourceLabel,
  canCombineAnalysisSources,
  CUSTOM_MODULE_ACTIVE_LIMIT,
  CUSTOM_MODULE_PROMPT_LIMIT,
  CUSTOM_MODULE_SAVED_LIMIT,
  CUSTOM_MODULE_TITLE_LIMIT,
  chinaMapLocations,
  chinaMapViewBox,
  wrapChartLabel,
  getAnalysisChartOptionsForSource,
  getMapLocationPaths,
  getRegionValueByMapId,
  hasAnalysisChart,
  isCustomModuleKey,
  newCustomModuleId,
  normalizeAnalysisChartKeys,
  resolveAnalysisPlatform,
  truncateByCodePoint,
  resultCustomModules,
  resultModuleKeys,
  regionFill,
  regionStroke,
  regionStrokeWidth,
  unmappedDomesticRegions,
  layoutWordCloud,
  WORD_CLOUD_DEFAULT_HEIGHT,
  WORD_CLOUD_DEFAULT_WIDTH,
  WORD_CLOUD_FONT_FAMILY,
  type PlacedWord
} from "../lib/analysisCharts";
import { platformLabel } from "../lib/platform";
import type {
  AnalysisChartKey,
  AnalysisModuleKey,
  AnalysisResult,
  AnalysisSource,
  AnalysisStrategy,
  ChartDatum,
  CustomAnalysisModule,
  Platform,
  UIConfig,
} from "../types";

interface Props {
  config: UIConfig;
  setConfig: Dispatch<SetStateAction<UIConfig>>;
  llmApiKey: string;
  setLlmApiKey: Dispatch<SetStateAction<string>>;
  hasComments: boolean;
  hasDynamics: boolean;
  commentsPlatform: Platform;
  analysisSource: AnalysisSource | null;
  onSelectAnalysisSource: (source: AnalysisSource) => void;
  analysisResult: AnalysisResult | null;
  onOpenResult: () => void;
  analysisStats?: {
    total_records?: number;
    analyzed_records?: number;
    risk_count?: number;
  };
}

const strategyOptions: Array<{ value: AnalysisStrategy; label: string }> = [
  { value: "sample", label: "抽样 + 聚合" },
  { value: "full", label: "全量分批" }
];

const colors = ["#1e73d6", "#fb7299", "#29bf73", "#f5a524", "#7c6ff6", "#16a3a8", "#ef4b5d", "#8b5cf6"];
const axisTick = { fontSize: 11, fill: "var(--muted)" };

export function AnalysisWorkspace({
  config,
  setConfig,
  llmApiKey,
  setLlmApiKey,
  hasComments,
  hasDynamics,
  commentsPlatform,
  analysisSource,
  onSelectAnalysisSource,
  analysisResult,
  onOpenResult,
  analysisStats,
}: Props) {
  const customModules = config.analysis_custom_modules ?? [];
  const customIds = customModules.map((item): string => item.id);
  const analysisPlatform = resolveAnalysisPlatform(analysisSource, commentsPlatform);
  const canCombine = canCombineAnalysisSources(hasComments, hasDynamics, commentsPlatform);
  const selectedKeys = normalizeAnalysisChartKeys(config.analysis_chart_keys, analysisSource, customIds, analysisPlatform);
  const availableChartOptions = getAnalysisChartOptionsForSource(analysisSource, analysisPlatform);
  const activeCustomCount = selectedKeys.filter(isCustomModuleKey).length;
  const [moduleDraft, setModuleDraft] = useState<CustomAnalysisModule | null>(null);
  const patch = (data: Partial<UIConfig>) => setConfig((prev) => ({ ...prev, ...data }));
  const canAnalyzeSource = Boolean(analysisSource);
  const [sampleSizeInput, setSampleSizeInput] = useState(String(config.analysis_sample_size));
  const [batchSizeInput, setBatchSizeInput] = useState(String(config.analysis_batch_size));

  useEffect(() => {
    setSampleSizeInput(String(config.analysis_sample_size));
  }, [config.analysis_sample_size]);

  useEffect(() => {
    setBatchSizeInput(String(config.analysis_batch_size));
  }, [config.analysis_batch_size]);

  const updateSampleSize = (value: string) => {
    const digits = onlyDigits(value);
    setSampleSizeInput(digits);
    if (digits !== "") {
      patch({ analysis_sample_size: Number.parseInt(digits, 10) });
    }
  };

  const updateBatchSize = (value: string) => {
    const digits = onlyDigits(value);
    setBatchSizeInput(digits);
    if (digits !== "") {
      patch({ analysis_batch_size: Number.parseInt(digits, 10) });
    }
  };

  const commitSampleSize = (value: string) => {
    if (value === "") {
      setSampleSizeInput("300");
      patch({ analysis_sample_size: 300 });
    }
  };

  const commitBatchSize = (value: string) => {
    if (value === "") {
      setBatchSizeInput("80");
      patch({ analysis_batch_size: 80 });
    }
  };

  const toggleChart = (key: AnalysisModuleKey) => {
    const selected = normalizeAnalysisChartKeys(config.analysis_chart_keys, analysisSource, customIds, analysisPlatform);
    if (selected.includes(key)) {
      if (selected.length === 1) return;
      patch({ analysis_chart_keys: selected.filter((item) => item !== key) });
      return;
    }
    // Each custom module costs prompt budget in every batch, so the number
    // running at once is capped rather than left to the user to discover.
    if (isCustomModuleKey(key) && selected.filter(isCustomModuleKey).length >= CUSTOM_MODULE_ACTIVE_LIMIT) return;
    patch({ analysis_chart_keys: [...selected, key] });
  };

  const startModuleDraft = () => {
    const id = newCustomModuleId(customIds);
    // No free id means creating would overwrite an existing module, so the
    // creation is refused outright rather than silently reusing one.
    if (!id) {
      toast.error("无法生成新的模块 ID，请先删除部分自定义模块后重试");
      return;
    }
    setModuleDraft({ id, title: "", prompt: "" });
  };

  const saveModuleDraft = () => {
    if (!moduleDraft) return;
    const title = truncateByCodePoint(moduleDraft.title.trim(), CUSTOM_MODULE_TITLE_LIMIT);
    const prompt = truncateByCodePoint(moduleDraft.prompt.trim(), CUSTOM_MODULE_PROMPT_LIMIT);
    if (!title || !prompt) return;
    const existing = customModules.some((item) => item.id === moduleDraft.id);
    if (!existing && customModules.length >= CUSTOM_MODULE_SAVED_LIMIT) return;
    const saved = { ...moduleDraft, title, prompt };
    patch({
      analysis_custom_modules: existing
        ? customModules.map((item) => (item.id === saved.id ? saved : item))
        : [...customModules, saved],
    });
    setModuleDraft(null);
  };

  const deleteModule = (id: string) => {
    // The selection is cleaned up with the module: a key nothing can render
    // must not survive in the saved configuration.
    patch({
      analysis_custom_modules: customModules.filter((item) => item.id !== id),
      analysis_chart_keys: selectedKeys.filter((item) => item !== id),
    });
    if (moduleDraft?.id === id) setModuleDraft(null);
  };

  return (
    <section className="workspace analysis-workspace">
      <div className="analysis-header">
        <div className="panel-title">
          <h2>舆论分析</h2>
          <p>调用 OpenAI 兼容接口分析情绪、主题、风险和互动层级</p>
        </div>
        <div className={canAnalyzeSource ? "data-state ready" : "data-state"}>
          <Database size={18} />
          {canAnalyzeSource ? "数据可分析" : "等待爬取数据"}
        </div>
      </div>

      <div className="analysis-config-grid">
        <label className="field wide">
          <span>Base URL</span>
          <input value={config.llm_base_url} onChange={(event) => patch({ llm_base_url: event.target.value })} placeholder="https://api.openai.com/v1" />
        </label>
        <label className="field">
          <span>模型</span>
          <input value={config.llm_model} onChange={(event) => patch({ llm_model: event.target.value })} placeholder="gpt-4.1-mini / deepseek-chat" />
        </label>
        <label className="field">
          <span>API Key</span>
          <input
            type="password"
            value={llmApiKey}
            onChange={(event) => setLlmApiKey(event.target.value)}
            placeholder="加密存储于本地凭据文件"
          />
        </label>
        <label className="field">
          <span>数据源</span>
          {hasComments || hasDynamics ? (
            <select
              value={analysisSource ?? ""}
              onChange={(event) => {
                const next = event.target.value as AnalysisSource;
                if (next === "all" && !canCombine) return;
                onSelectAnalysisSource(next);
              }}
            >
              {hasComments ? (
                <option value="comments">
                  评论数据（{platformLabel(commentsPlatform)}）
                </option>
              ) : null}
              {hasDynamics ? (
                <option value="dynamics">动态数据（B 站）</option>
              ) : null}
              {hasComments && hasDynamics ? (
                <option value="all" disabled={!canCombine}>
                  {canCombine
                    ? "评论 + 动态（B 站）"
                    : "评论 + 动态（跨平台暂不支持合并）"}
                </option>
              ) : null}
            </select>
          ) : (
            <input value="等待爬取数据" readOnly aria-readonly="true" />
          )}
        </label>
        <label className="field">
          <span>分析策略</span>
          <select value={config.analysis_strategy} onChange={(event) => patch({ analysis_strategy: event.target.value as AnalysisStrategy })}>
            {strategyOptions.map((item) => (
              <option key={item.value} value={item.value}>
                {item.label}
              </option>
            ))}
          </select>
        </label>
        {config.analysis_strategy === "sample" ? (
          <label className="field">
            <span>抽样数量</span>
            <input
              type="text"
              inputMode="numeric"
              pattern="[0-9]*"
              value={sampleSizeInput}
              onChange={(event) => updateSampleSize(event.target.value)}
              onBlur={(event) => commitSampleSize(event.currentTarget.value)}
            />
          </label>
        ) : null}
        <label className="field">
          <span>分批大小</span>
          <input
            type="text"
            inputMode="numeric"
            pattern="[0-9]*"
            value={batchSizeInput}
            onChange={(event) => updateBatchSize(event.target.value)}
            onBlur={(event) => commitBatchSize(event.currentTarget.value)}
          />
        </label>
      </div>

      <div className="analysis-module-picker">
        <div className="module-picker-title">
          <Tags size={17} />
          <strong>分析模块</strong>
          <span>{selectedKeys.length} 项</span>
        </div>
        <div className="module-option-grid">
          {availableChartOptions.map((item) => {
            const checked = selectedKeys.includes(item.key);
            return (
              <label className={checked ? "module-option selected" : "module-option"} key={item.key}>
                <input type="checkbox" checked={checked} onChange={() => toggleChart(item.key)} disabled={checked && selectedKeys.length === 1} />
                <span>
                  <strong>{item.label}</strong>
                  <small>{item.description}</small>
                </span>
              </label>
            );
          })}
          {customModules.map((item) => {
            const checked = selectedKeys.includes(item.id);
            const atCap = !checked && activeCustomCount >= CUSTOM_MODULE_ACTIVE_LIMIT;
            return (
              <div className={checked ? "module-option selected" : "module-option"} key={item.id}>
                <label>
                  <input
                    type="checkbox"
                    checked={checked}
                    onChange={() => toggleChart(item.id)}
                    disabled={atCap || (checked && selectedKeys.length === 1)}
                  />
                  <span>
                    <strong>{item.title}</strong>
                    <small>{atCap ? `最多同时启用 ${CUSTOM_MODULE_ACTIVE_LIMIT} 个自定义模块` : "自定义文本模块"}</small>
                  </span>
                </label>
                <span className="module-option-actions">
                  <button type="button" onClick={() => setModuleDraft({ ...item })}>编辑</button>
                  <button type="button" onClick={() => deleteModule(item.id)}>删除</button>
                </span>
              </div>
            );
          })}
        </div>
        {moduleDraft ? (
          <div className="module-editor">
            <input
              type="text"
              value={moduleDraft.title}
              placeholder="模块标题，例如：传播路径"
              onChange={(event) =>
                setModuleDraft({
                  ...moduleDraft,
                  title: truncateByCodePoint(event.target.value, CUSTOM_MODULE_TITLE_LIMIT),
                })
              }
            />
            <textarea
              value={moduleDraft.prompt}
              rows={4}
              placeholder="描述希望从什么角度分析，例如：分析争议是如何扩散的，谁在推动"
              onChange={(event) =>
                setModuleDraft({
                  ...moduleDraft,
                  prompt: truncateByCodePoint(event.target.value, CUSTOM_MODULE_PROMPT_LIMIT),
                })
              }
            />
            <div className="module-editor-actions">
              <small>{Array.from(moduleDraft.prompt).length}/{CUSTOM_MODULE_PROMPT_LIMIT}</small>
              <button type="button" onClick={() => setModuleDraft(null)}>取消</button>
              <button
                type="button"
                className="primary"
                disabled={!moduleDraft.title.trim() || !moduleDraft.prompt.trim()}
                onClick={saveModuleDraft}
              >
                保存
              </button>
            </div>
          </div>
        ) : (
          <button
            type="button"
            className="module-add"
            disabled={customModules.length >= CUSTOM_MODULE_SAVED_LIMIT}
            onClick={() => startModuleDraft()}
          >
            {customModules.length >= CUSTOM_MODULE_SAVED_LIMIT
              ? `最多保存 ${CUSTOM_MODULE_SAVED_LIMIT} 个自定义模块`
              : "+ 添加自定义模块"}
          </button>
        )}
      </div>

      <div className="analysis-data-row">
        <span className={hasComments ? "source-pill ready" : "source-pill"}>
          评论数据：{hasComments ? `已就绪（${platformLabel(commentsPlatform)}）` : "暂无"}
        </span>
        <span className={hasDynamics ? "source-pill ready" : "source-pill"}>
          动态数据：{hasDynamics ? "已就绪（B 站）" : "暂无"}
        </span>
        <span className={analysisSource ? "source-pill ready" : "source-pill"}>
          当前分析：{analysisSourceLabel(analysisSource, analysisSource === "comments" ? commentsPlatform : undefined)}
        </span>
        {hasComments && hasDynamics && commentsPlatform === "douyin" ? (
          <span className="source-pill warning">跨平台限制：仅支持单平台独立分析</span>
        ) : null}
        <span className="source-pill">策略：{config.analysis_strategy === "sample" ? "抽样聚合" : "全量分批"}</span>
      </div>

      {analysisResult ? (
        <div className="analysis-result-entry">
          <div>
            <strong>分析结果已就绪</strong>
            <p>已分析 {analysisResult.overview.analyzed_records ?? 0} 条样本，在结果大屏中查看完整总结与图表。</p>
          </div>
          <button className="primary-button" onClick={onOpenResult}>
            <Maximize2 size={17} />
            查看结果大屏
          </button>
        </div>
      ) : analysisStats?.analyzed_records ? <MissingAnalysisResult /> : <EmptyAnalysis />}
    </section>
  );
}

export function AnalysisResultScreen({ result, onClose }: { result: AnalysisResult; onClose: () => void }) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const closeScreen = () => {
    dialogRef.current!.close();
    onClose();
  };

  useEffect(() => {
    const dialog = dialogRef.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);

  return (
    <dialog
      ref={dialogRef}
      className="analysis-result-screen"
      aria-labelledby="analysis-result-title"
      onCancel={(event) => {
        event.preventDefault();
        closeScreen();
      }}
      onClick={(event) => {
        if (event.target !== event.currentTarget) return;
        const bounds = event.currentTarget.getBoundingClientRect();
        if (
          event.clientX < bounds.left || event.clientX > bounds.right ||
          event.clientY < bounds.top || event.clientY > bounds.bottom
        ) closeScreen();
      }}
    >
      <div className="analysis-result-heading">
        <div>
          <h2 id="analysis-result-title">舆论分析结果</h2>
          <p>
            {platformLabel(result.meta.platform ?? "bilibili")} · {analysisSourceLabel(result.meta.source)} ·{" "}
            {result.meta.strategy === "sample" ? "抽样聚合" : "全量分批"}
          </p>
        </div>
        <button className="analysis-result-close" aria-label="关闭结果大屏" onClick={closeScreen} autoFocus>
          <X size={20} />
        </button>
      </div>
      <div className="analysis-result-body">
        <AnalysisDashboard result={result} />
      </div>
    </dialog>
  );
}

function AnalysisDashboard({ result }: { result: AnalysisResult }) {
  const customTitles = new Map((result.meta.custom_modules ?? []).map((item) => [item.id as string, item.title]));
  const activeLabels = resultModuleKeys(result)
    .map((key) => customTitles.get(key) ?? analysisChartOptions.find((item) => item.key === key)?.label)
    .filter(Boolean)
    .join(" / ");
  const overviewCards = [
    { icon: Gauge, label: "分析样本", value: `${result.overview.analyzed_records ?? 0}/${result.overview.total_records ?? 0}` },
    { icon: BrainCircuit, label: "主题数", value: result.topic_counts.length },
    { icon: AlertTriangle, label: "风险点", value: result.risk_points.length },
    { icon: FileText, label: "批次数", value: result.meta.batch_count }
  ];
  const topicData = result.topic_counts;
  const topicRowHeight = Math.max(36, ...topicData.map((item) => wrapChartLabel(item.name, 12).length * 14 + 12));
  const topicChartHeight = Math.max(260, topicData.length * topicRowHeight + 62);

  return (
    <div className="analysis-dashboard">
      <div className="analysis-summary">
        <strong>分析总结</strong>
        <p>{result.summary}</p>
        {result.summary_points?.length ? (
          <ul className="summary-point-list">
            {result.summary_points.map((item) => (
              <li key={item}>{item}</li>
            ))}
          </ul>
        ) : null}
        <span className="analysis-module-badge">本次模块：{activeLabels}</span>
      </div>
      <div className="analysis-metrics">
        {overviewCards.map((item) => {
          const Icon = item.icon;
          return (
            <div className="analysis-metric" key={item.label}>
              <Icon size={18} />
              <strong>{item.value}</strong>
              <span>{item.label}</span>
            </div>
          );
        })}
      </div>
      <div className="chart-grid">
        {hasAnalysisChart(result, "sentiment_distribution") ? (
          <ChartPanel title="情绪分布">
            {result.sentiment_counts.length ? (
              <ResponsiveContainer width="100%" height={250}>
                <PieChart>
                  <Pie
                    data={result.sentiment_counts}
                    dataKey="value"
                    nameKey="name"
                    innerRadius={52}
                    outerRadius={82}
                    paddingAngle={3}
                    labelLine
                    label={renderPieLabel}
                  >
                    {result.sentiment_counts.map((_, index) => (
                      <Cell key={index} fill={colors[index % colors.length]} />
                    ))}
                  </Pie>
                  <Tooltip content={<ChartTooltip />} />
                </PieChart>
              </ResponsiveContainer>
            ) : (
              <EmptyChart />
            )}
          </ChartPanel>
        ) : null}
        {hasAnalysisChart(result, "topic_ranking") ? (
          <ChartPanel title="主题排行" className="topic-chart-panel">
            {topicData.length ? (
              <div className="chart-scroll">
                <ResponsiveContainer width="100%" height={topicChartHeight}>
                  <BarChart data={topicData} layout="vertical" margin={{ top: 8, right: 28, bottom: 4, left: 0 }}>
                    <CartesianGrid strokeDasharray="3 3" horizontal={false} />
                    <XAxis type="number" tick={axisTick} allowDecimals={false} />
                    <YAxis type="category" dataKey="name" width={150} interval={0} tick={renderTopicTick} tickLine={false} axisLine={false} />
                    <Tooltip content={<ChartTooltip />} cursor={{ fill: "rgba(30, 115, 214, 0.08)" }} />
                    <Bar dataKey="value" radius={[0, 8, 8, 0]} fill="#1e73d6" maxBarSize={32} />
                  </BarChart>
                </ResponsiveContainer>
              </div>
            ) : (
              <EmptyChart />
            )}
          </ChartPanel>
        ) : null}
        {hasAnalysisChart(result, "time_trend") ? (
          <ChartPanel title="时间趋势">
            {result.time_series.length ? (
              <ResponsiveContainer width="100%" height={220}>
                <LineChart data={result.time_series}>
                  <CartesianGrid strokeDasharray="3 3" vertical={false} />
                  <XAxis dataKey="name" tick={axisTick} />
                  <YAxis width={34} tick={axisTick} />
                  <Tooltip content={<ChartTooltip />} />
                  <Line type="monotone" dataKey="count" name="数量" stroke="#1e73d6" strokeWidth={3} dot={false} />
                  <Line type="monotone" dataKey="likes" name="点赞" stroke="#fb7299" strokeWidth={2} dot={false} />
                </LineChart>
              </ResponsiveContainer>
            ) : (
              <EmptyChart />
            )}
          </ChartPanel>
        ) : null}
        {hasAnalysisChart(result, "level_distribution") ? (
          <ChartPanel title="等级分布">
            {result.user_level_counts.length ? (
              <ResponsiveContainer width="100%" height={220}>
                <BarChart data={result.user_level_counts}>
                  <CartesianGrid strokeDasharray="3 3" vertical={false} />
                  <XAxis dataKey="name" tick={axisTick} />
                  <YAxis width={34} tick={axisTick} />
                  <Tooltip content={<ChartTooltip />} cursor={{ fill: "rgba(41, 191, 115, 0.08)" }} />
                  <Bar dataKey="value" radius={[8, 8, 0, 0]} fill="#29bf73" />
                </BarChart>
              </ResponsiveContainer>
            ) : (
              <EmptyChart />
            )}
          </ChartPanel>
        ) : null}
        {hasAnalysisChart(result, "region_map") ? (
          <ChartPanel title="地域分布" className="region-chart-panel">
            <RegionMap regionCounts={result.region_counts} overseasCounts={result.overseas_region_counts} />
          </ChartPanel>
        ) : null}
        {hasAnalysisChart(result, "word_cloud") ? (
          <ChartPanel title="词云图" className="word-cloud-panel">
            <WordCloud image={result.word_cloud_image} imagePath={result.word_cloud_image_path} data={result.word_counts} />
          </ChartPanel>
        ) : null}
      </div>
      {hasAnalysisChart(result, "deep_analysis") ? <DeepAnalysisBlock result={result} /> : null}
      <CustomModuleBlocks result={result} />
      <StackedAnalysisCards
        title="分析要点"
        cards={[
          { title: "关键洞察", items: result.insights, empty: "暂无洞察" },
          { title: "风险点", items: result.risk_points, empty: "暂无明显风险点" },
          { title: "代表性评论", items: result.notable_quotes, empty: "暂无代表性评论" },
        ]}
      />
    </div>
  );
}

function RegionMap({ regionCounts, overseasCounts }: { regionCounts: ChartDatum[]; overseasCounts: ChartDatum[] }) {
  const totalValue = [...regionCounts, ...overseasCounts].reduce((sum, item) => sum + numberValue(item), 0);
  const maxPercent = totalValue > 0 ? Math.max(...regionCounts.map((item) => (numberValue(item) / totalValue) * 100), 0) : 0;
  const sideList = [...unmappedDomesticRegions(regionCounts), ...overseasCounts.filter((item) => numberValue(item) > 0)].slice(0, 8);
  return (
    <div className="region-map-layout">
      <svg className="china-map" viewBox={chinaMapViewBox} role="img" aria-label="中国地域分布">
        {chinaMapLocations.map((location) => {
          const value = getRegionValueByMapId(regionCounts, location.id);
          const paths = getMapLocationPaths(location);
          return (
            <g key={location.id}>
              <g className="map-region-layer">
                {paths.map((path, index) => (
                  <path
                    key={`${location.id}-${index}`}
                    d={path}
                    transform={location.transform}
                    fill={regionFill(value, totalValue)}
                    stroke={regionStroke(value, totalValue)}
                    strokeWidth={regionStrokeWidth(value, totalValue)}
                  >
                    <title>
                      {location.name}: {value}
                    </title>
                  </path>
                ))}
              </g>
            </g>
          );
        })}
      </svg>
      <div className="region-side">
        <div>
          <MapPinned size={16} />
          <strong>海外 / 未上图</strong>
        </div>
        {sideList.length ? (
          sideList.map((item) => (
            <p key={item.name}>
              <span>{item.name}</span>
              <b>{numberValue(item)}</b>
            </p>
          ))
        ) : (
          <p className="muted-row">暂无数据</p>
        )}
        <small>颜色按占总人数百分比分档，地区标值仍为人数，总人数 {totalValue}，最高占比 {formatPercentValue(maxPercent)}</small>
      </div>
    </div>
  );
}

function WordCloud({ image, imagePath, data }: { image?: string; imagePath?: string; data: ChartDatum[] }) {
  const trimmedImage = image?.trim() || "";
  const trimmedPath = imagePath?.trim() || "";
  const source = trimmedImage || (trimmedPath && isTauri() ? convertFileSrc(trimmedPath) : "");
  const [imageFailed, setImageFailed] = useState(false);

  useEffect(() => {
    setImageFailed(false);
  }, [source]);

  const useBackendImage = Boolean(source) && !imageFailed;
  const layout = useMemo(
    () =>
      useBackendImage
        ? null
        : layoutWordCloud(data, { width: WORD_CLOUD_DEFAULT_WIDTH, height: WORD_CLOUD_DEFAULT_HEIGHT }),
    [data, useBackendImage],
  );
  const [hovered, setHovered] = useState<PlacedWord | null>(null);

  if (useBackendImage) {
    return (
      <div className="word-cloud" aria-label="词云图">
        <img
          className="word-cloud-image"
          src={source}
          alt={`词云图，包含 ${data.length} 个高频词`}
          onError={() => setImageFailed(true)}
        />
      </div>
    );
  }

  if (!layout || layout.words.length === 0) return <EmptyChart />;

  return (
    <div className="word-cloud" aria-label="词云图">
      <div className="word-cloud-stage">
        <svg
          className={hovered ? "word-cloud-svg has-hover" : "word-cloud-svg"}
          viewBox={`0 0 ${layout.width} ${layout.height}`}
          role="img"
          aria-label={`词云图，包含 ${layout.words.length} 个高频词`}
          onMouseLeave={() => setHovered(null)}
        >
          {layout.words.map((word) => {
            const isActive = hovered?.text === word.text;
            const transform = word.rotate !== 0 ? `rotate(${word.rotate} ${word.x} ${word.y})` : undefined;
            return (
              <text
                key={word.text}
                className={isActive ? "word-cloud-word active" : "word-cloud-word"}
                x={word.x}
                y={word.y}
                transform={transform}
                textAnchor="middle"
                dominantBaseline="central"
                fontFamily={WORD_CLOUD_FONT_FAMILY}
                fontSize={word.fontSize}
                fontWeight={word.fontWeight}
                fill={word.color}
                onMouseEnter={() => setHovered(word)}
                onFocus={() => setHovered(word)}
                onBlur={() => setHovered((current) => (current?.text === word.text ? null : current))}
                tabIndex={0}
              >
                <title>{`${word.text}：${word.value} 次`}</title>
                {word.text}
              </text>
            );
          })}
        </svg>
        {hovered ? (
          <div className="word-cloud-tooltip chart-tooltip" role="status" aria-live="polite">
            <strong>{hovered.text}</strong>
            <p>
              <i style={{ background: hovered.color }} />
              <span>频次</span>
              <b>{hovered.value} 次</b>
            </p>
            <p>
              <i style={{ background: "var(--muted)" }} />
              <span>占比</span>
              <b>{formatPercentValue(hovered.share * 100)}</b>
            </p>
          </div>
        ) : null}
      </div>
    </div>
  );
}

type TooltipPayloadItem = {
  name?: string;
  value?: number | string;
  color?: string;
  dataKey?: string | number;
  payload?: Record<string, unknown>;
};

function ChartTooltip({ active, payload, label }: { active?: boolean; payload?: TooltipPayloadItem[]; label?: unknown }) {
  if (!active || !payload?.length) return null;
  const first = payload[0];
  const firstPayload = first.payload || {};
  const title = String(firstPayload.name ?? label ?? first.name ?? "");
  return (
    <div className="chart-tooltip">
      {title ? <strong>{title}</strong> : null}
      {payload.map((item, index) => {
        const name = tooltipSeriesName(item);
        return (
          <p key={`${name}-${index}`}>
            <i style={{ background: item.color || colors[index % colors.length] }} />
            <span>{name}</span>
            <b>{formatTooltipValue(item.value)}</b>
          </p>
        );
      })}
    </div>
  );
}

function CustomModuleBlocks({ result }: { result: AnalysisResult }) {
  const modules = resultCustomModules(result);
  if (!modules.length) return null;
  return (
    <StackedAnalysisCards
      title="自定义分析"
      cards={modules.map((item) => ({ title: item.title, items: [item.text], empty: "暂无分析" }))}
    />
  );
}

function DeepAnalysisBlock({ result }: { result: AnalysisResult }) {
  return (
    <StackedAnalysisCards
      title="舆论深入剖析"
      cards={[
        { title: "社会学视角", items: [result.deep_analysis.sociology], empty: "暂无剖析" },
        { title: "心理学视角", items: [result.deep_analysis.psychology], empty: "暂无剖析" },
        { title: "哲学视角", items: [result.deep_analysis.philosophy], empty: "暂无剖析" },
      ]}
    />
  );
}

function ChartPanel({ title, children, className = "" }: { title: string; children: ReactNode; className?: string }) {
  return (
    <div className={["chart-panel", className].filter(Boolean).join(" ")}>
      <strong>{title}</strong>
      {children}
    </div>
  );
}

function StackedAnalysisCards({ title, cards }: { title: string; cards: Array<{ title: string; items: string[]; empty: string }> }) {
  return (
    <section className="stacked-analysis-group">
      <strong>{title}</strong>
      <div className="stacked-analysis-cards">
        {cards.map((card) => {
          const values = card.items.map((item) => String(item || "").trim()).filter(Boolean);
          return (
            <article className="stacked-analysis-card" key={card.title}>
              <h3>{card.title}</h3>
              {(values.length ? values : [card.empty]).map((item, index) => (
                <p key={`${card.title}-${index}`}>{item}</p>
              ))}
            </article>
          );
        })}
      </div>
    </section>
  );
}

function EmptyChart() {
  return <div className="empty-chart">暂无图表数据</div>;
}

function EmptyAnalysis() {
  return (
    <div className="analysis-empty">
      <BrainCircuit size={42} />
      <strong>完成爬取后开始分析</strong>
      <p>可先抓取评论或动态，再在底部点击“开始分析”生成舆论摘要和可视化图表。</p>
    </div>
  );
}

function MissingAnalysisResult() {
  return (
    <div className="analysis-empty">
      <BrainCircuit size={42} />
      <strong>分析已完成，结果正在同步</strong>
      <p>如果图表没有自动出现，请重新安装最新测试包后再次分析。</p>
    </div>
  );
}

function renderTopicTick({ x, y, payload }: YAxisTickContentProps) {
  const lines = wrapChartLabel(payload.value, 12);
  return (
    <text x={x} y={y} textAnchor="end" fill="var(--muted)" fontSize={11}>
      {lines.map((line, index) => (
        <tspan key={index} x={x} dy={index === 0 ? 4 - (lines.length - 1) * 7 : 14}>{line}</tspan>
      ))}
    </text>
  );
}

function renderPieLabel(props: { name?: string; value?: number; percent?: number; x?: number; y?: number; textAnchor?: string }) {
  const { name, value, percent, x, y, textAnchor } = props;
  if (typeof x !== "number" || typeof y !== "number") return null;
  const anchor = textAnchor === "start" || textAnchor === "middle" || textAnchor === "end" ? textAnchor : "middle";
  return (
    <text x={x} y={y} textAnchor={anchor} fill="var(--text)" fontSize={12}>
      {name} {value ?? 0} ({((percent ?? 0) * 100).toFixed(1)}%)
    </text>
  );
}

function onlyDigits(value: string) {
  return value.replace(/\D/g, "");
}

function numberValue(item: ChartDatum) {
  const value = item.value ?? item.count ?? 0;
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function formatPercentValue(value: number) {
  return `${Number(value.toFixed(2))}%`;
}

function tooltipSeriesName(item: TooltipPayloadItem) {
  const key = String(item.dataKey ?? item.name ?? "");
  if (key === "value") return "数量";
  if (key === "count") return "数量";
  if (key === "likes") return "点赞";
  return String(item.name ?? "数值");
}

function formatTooltipValue(value: unknown) {
  if (typeof value === "number") return Number.isInteger(value) ? String(value) : value.toFixed(2);
  return String(value ?? "-");
}
