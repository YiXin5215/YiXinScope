import { useEffect, useState } from "react";
import { api } from "../api";
import { onBacktestProgress, type BacktestProgress } from "../api/events";
import {
  BacktestForm,
  defaultForm,
  toRequest,
  type BacktestFormState,
} from "../BacktestForm";
import { BacktestResultView } from "../components/BacktestResultView";
import { errorText } from "../format";
import type { BacktestResult, InstrumentSpec, StrategyInfo } from "../types";
import { Card, Empty, ErrorBanner } from "../ui";

export default function BacktestPage({
  instruments,
  strategies,
}: {
  instruments: InstrumentSpec[];
  strategies: StrategyInfo[];
}) {
  // 合约与周期由「数据」页的数据集决定，表单只留空位，数据就绪后自动选中第一份。
  const [form, setForm] = useState<BacktestFormState>(() => defaultForm("", "", strategies));
  const [result, setResult] = useState<BacktestResult | null>(null);
  const [busy, setBusy] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [reportPath, setReportPath] = useState("");
  const [error, setError] = useState("");
  const [progress, setProgress] = useState<BacktestProgress | null>(null);

  // 进度事件全局广播，只有本页挂载时订阅，避免其他页面也收到。
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void onBacktestProgress((p) => setProgress(p)).then((un) => {
      if (disposed) un();
      else unlisten = un;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const run = async () => {
    setBusy(true);
    setError("");
    setProgress(null);
    try {
      setResult(await api.runBacktest(toRequest(form)));
    } catch (e) {
      // 用户主动取消不算失败，不弹错误条。
      const text = errorText(e);
      if (!text.includes("已取消")) setError(text);
      setResult(null);
    } finally {
      setBusy(false);
      setProgress(null);
    }
  };

  const cancel = () => {
    void api.cancelBacktest();
  };

  const exportReport = async () => {
    setExporting(true);
    setError("");
    try {
      setReportPath(await api.exportReport(toRequest(form)));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setExporting(false);
    }
  };

  return (
    <>
      <div className="page-head">
        <div>
          <h1>回测</h1>
          <p>T 根收盘出信号，T+1 开盘成交；含滑点、手续费、平今费率与涨跌停钳制。</p>
        </div>
        <div className="row gap">
          {result && (
            <button className="ghost" onClick={() => void exportReport()} disabled={exporting}>
              {exporting ? "生成中…" : "导出 HTML 报告"}
            </button>
          )}
          {busy && (
            <button className="ghost" onClick={cancel}>
              取消
            </button>
          )}
          <button className="primary" onClick={() => void run()} disabled={busy}>
            {busy ? "运行中…" : "开始回测"}
          </button>
        </div>
      </div>

      {busy && progress && progress.total > 0 && (
        <div className="progress-strip" role="status" aria-live="polite">
          <span className="muted small">
            已处理 {progress.processed} / {progress.total} 根
            {progress.current ? ` · ${progress.current}` : ""}
          </span>
          <div className="progress">
            <i style={{ width: `${Math.min(100, (progress.processed / progress.total) * 100)}%` }} />
          </div>
        </div>
      )}

      {error && <ErrorBanner message={error} onClose={() => setError("")} />}
      {reportPath && (
        <div className="banner">
          <span>报告已生成：{reportPath}</span>
          <button className="link" onClick={() => setReportPath("")}>
            关闭
          </button>
        </div>
      )}

      <div className="split">
        <Card title="参数">
          <BacktestForm
            value={form}
            onChange={setForm}
            instruments={instruments}
            strategies={strategies}
          />
        </Card>

        <div>
          {!result ? (
            <Card title="结果">
              <Empty text="设置参数后点击「开始回测」" />
            </Card>
          ) : (
            <BacktestResultView result={result} instruments={instruments} />
          )}
        </div>
      </div>
    </>
  );
}
