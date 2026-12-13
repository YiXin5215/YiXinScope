import {
  Component,
  useEffect,
  useId,
  useRef,
  useState,
  type ErrorInfo,
  type ReactNode,
} from "react";

/** 折叠状态读写：localStorage 在隐私模式可能抛错，读写都兜底。 */
function loadCollapsed(key: string): boolean {
  try {
    return window.localStorage.getItem(key) === "0";
  } catch {
    return false;
  }
}

function saveCollapsed(key: string, collapsed: boolean) {
  try {
    window.localStorage.setItem(key, collapsed ? "0" : "1");
  } catch {
    // 隐私模式等场景写失败不影响功能，仅失去记忆。
  }
}

export function Card({
  title,
  subtitle,
  actions,
  children,
  className = "",
  dense = false,
  flush = false,
  collapsible = false,
  storageKey,
}: {
  title?: ReactNode;
  subtitle?: ReactNode;
  actions?: ReactNode;
  children: ReactNode;
  className?: string;
  /** 紧凑模式：缩小内边距，适合交易台的多面板布局。 */
  dense?: boolean;
  /** 去掉主体内边距，表格/图表可自行贴边。 */
  flush?: boolean;
  /** 标题行可点击折叠；折叠用 CSS 隐藏主体而非卸载，保留内部状态。 */
  collapsible?: boolean;
  /** 折叠状态持久化键；缺省仅当前会话内记忆。 */
  storageKey?: string;
}) {
  const [collapsed, setCollapsed] = useState(() => (storageKey ? loadCollapsed(storageKey) : false));
  const toggle = () => {
    if (!collapsible) return;
    setCollapsed((v) => {
      saveCollapsed(storageKey ?? "", !v);
      return !v;
    });
  };
  return (
    <section className={`card ${dense ? "dense" : ""} ${collapsed ? "collapsed" : ""} ${className}`}>
      {(title || actions) && (
        <header
          className={`card-head ${collapsible ? "collapsible" : ""}`}
          onClick={collapsible ? toggle : undefined}
          aria-expanded={collapsible ? !collapsed : undefined}
          role={collapsible ? "button" : undefined}
          tabIndex={collapsible ? 0 : undefined}
          onKeyDown={
            collapsible
              ? (e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    toggle();
                  }
                }
              : undefined
          }
        >
          <div>
            {title && <h2>{title}</h2>}
            {subtitle && <p className="muted small">{subtitle}</p>}
          </div>
          {actions && (
            <div className="row gap" onClick={collapsible ? (e) => e.stopPropagation() : undefined}>
              {actions}
            </div>
          )}
          {collapsible && <span className="card-caret" aria-hidden="true" />}
        </header>
      )}
      <div className={flush ? "card-body flush" : "card-body"}>{children}</div>
    </section>
  );
}

/** 键盘快捷键提示。 */
export function Kbd({ children }: { children: ReactNode }) {
  return <kbd className="kbd">{children}</kbd>;
}

/** 最近一次数值变化方向，用于行情闪烁高亮。 */
export function useFlash(value: number | null | undefined): "up" | "down" | "" {
  const prev = useRef(value);
  const [flash, setFlash] = useState<"up" | "down" | "">("");

  useEffect(() => {
    if (value === null || value === undefined) return;
    const before = prev.current;
    prev.current = value;
    if (before === null || before === undefined || before === value) return;
    setFlash(value > before ? "up" : "down");
    const timer = window.setTimeout(() => setFlash(""), 520);
    return () => window.clearTimeout(timer);
  }, [value]);

  return flash;
}

/** 极简分段切换，交易台的面板/周期共用。 */
export function Tabs<T extends string>({
  items,
  value,
  onChange,
  className = "",
}: {
  items: { key: T; label: ReactNode }[];
  value: T;
  onChange: (key: T) => void;
  className?: string;
}) {
  return (
    <div className={`seg ${className}`}>
      {items.map((item) => (
        <button
          key={item.key}
          type="button"
          className={item.key === value ? "active" : ""}
          aria-pressed={item.key === value}
          onClick={() => onChange(item.key)}
        >
          {item.label}
        </button>
      ))}
    </div>
  );
}

export function Field({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string;
  children: ReactNode;
}) {
  return (
    <label className="field">
      <span className="field-label" title={hint}>
        {label}
        {hint && <em className="muted"> {hint}</em>}
      </span>
      {children}
    </label>
  );
}

export function Stat({
  label,
  value,
  tone = "plain",
  hint,
}: {
  label: string;
  value: ReactNode;
  tone?: "plain" | "up" | "down";
  /** 悬停说明，用于口径类指标（如 β、半衰期）的来源。 */
  hint?: string;
}) {
  return (
    <div className={`stat ${tone}`} title={hint}>
      <span className="stat-label">{label}</span>
      <span className="stat-value">{value}</span>
    </div>
  );
}

/**
 * 可排序表头：th 保留 columnheader 语义并给出 aria-sort，
 * 真正的点击/键盘目标由内部按钮承担，避免给 th 加 role 破坏表格语义。
 */
export function SortTh({
  label,
  active = false,
  ascending = true,
  onClick,
}: {
  label: ReactNode;
  /** 当前是否按该列排序，决定 aria-sort 取值。 */
  active?: boolean;
  ascending?: boolean;
  onClick: () => void;
}) {
  return (
    <th scope="col" aria-sort={active ? (ascending ? "ascending" : "descending") : "none"}>
      <button type="button" className="th-sort" onClick={onClick}>
        <span>{label}</span>
        <span className="th-sort-mark" aria-hidden="true">
          {active ? (ascending ? "↑" : "↓") : ""}
        </span>
      </button>
    </th>
  );
}

/**
 * 弹窗焦点管理：打开时把焦点移入弹窗，Tab / Shift+Tab 在弹窗内循环，
 * 关闭后把焦点还给触发元素，键盘用户不会掉回页面顶部。
 * Esc 交给调用方处理（行情源弹窗是强制选择，不应被 Esc 关掉）。
 */
export function useFocusTrap<T extends HTMLElement>(active = true) {
  const ref = useRef<T>(null);

  useEffect(() => {
    if (!active) return;
    const host = ref.current;
    if (!host) return;
    const previous = document.activeElement as HTMLElement | null;

    const focusable = () =>
      Array.from(
        host.querySelectorAll<HTMLElement>(
          'a[href], button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])',
        ),
      );

    const first = host.querySelector<HTMLElement>("[data-autofocus]") ?? focusable()[0];
    (first ?? host).focus();

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Tab") return;
      const items = focusable();
      if (items.length === 0) {
        e.preventDefault();
        return;
      }
      const firstEl = items[0];
      const lastEl = items[items.length - 1];
      const current = document.activeElement as HTMLElement | null;
      const inside = current ? host.contains(current) : false;
      if (!e.shiftKey && (!inside || current === lastEl)) {
        e.preventDefault();
        firstEl.focus();
      } else if (e.shiftKey && (!inside || current === firstEl)) {
        e.preventDefault();
        lastEl.focus();
      }
    };

    host.addEventListener("keydown", onKeyDown);
    return () => {
      host.removeEventListener("keydown", onKeyDown);
      previous?.focus?.();
    };
  }, [active]);

  return ref;
}

export function ErrorBanner({ message, onClose }: { message: string; onClose: () => void }) {
  return (
    <div className="banner error" role="alert">
      <span style={{ whiteSpace: "pre-line" }}>{message}</span>
      <button className="link" onClick={onClose}>
        关闭
      </button>
    </div>
  );
}

/** 页面级错误边界：单个面板渲染失败时保留外壳，只替换出错区域。 */
export class ErrorBoundary extends Component<
  { children: ReactNode; label?: string },
  { error: Error | null }
> {
  state: { error: Error | null } = { error: null };

  static getDerivedStateFromError(error: Error) {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("[ui] 面板渲染异常", error, info.componentStack);
  }

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    return (
      <div className="banner error" role="alert">
        <span style={{ whiteSpace: "pre-line" }}>
          {this.props.label ?? "该面板"}渲染出错：{error.message}
        </span>
        <button className="link" onClick={() => this.setState({ error: null })}>
          重试
        </button>
      </div>
    );
  }
}

export function Empty({ text }: { text: string }) {
  return (
    <div className="empty">
      <svg
        className="empty-icon"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth={1.3}
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
      >
        <rect x="3" y="4" width="18" height="16" rx="2.5" />
        <path d="M3 9h18M8 9v11" />
      </svg>
      <span>{text}</span>
    </div>
  );
}

/** 页面懒加载时的骨架占位，避免整页白屏。 */
export function PageLoading() {
  return (
    <div className="page-loading" aria-busy="true" aria-label="加载中">
      <div className="skeleton sk-title" />
      <div className="skeleton sk-sub" />
      <div className="skeleton sk-card" />
      <div className="skeleton sk-card tall" />
    </div>
  );
}

/** 迷你权益曲线：纯 SVG，避免引入图表库。 */
export function Sparkline({
  values,
  width = 640,
  height = 140,
  color = "var(--accent)",
}: {
  values: number[];
  width?: number;
  height?: number;
  color?: string;
}) {
  const rawId = useId();
  const gradientId = `spark-${rawId.replace(/[^a-zA-Z0-9_-]/g, "")}`;

  if (values.length < 2) return <Empty text="数据不足，无法绘制曲线" />;
  const min = Math.min(...values);
  const max = Math.max(...values);
  const span = max - min || 1;
  const step = width / (values.length - 1);
  const points = values
    .map((v, i) => `${(i * step).toFixed(2)},${(height - ((v - min) / span) * height).toFixed(2)}`)
    .join(" ");
  const area = `0,${height} ${points} ${width},${height}`;
  const grid = [0.25, 0.5, 0.75];

  return (
    <svg className="spark" viewBox={`0 0 ${width} ${height}`} preserveAspectRatio="none">
      <defs>
        <linearGradient id={gradientId} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stopColor={color} stopOpacity={0.3} />
          <stop offset="100%" stopColor={color} stopOpacity={0} />
        </linearGradient>
      </defs>
      {grid.map((g) => (
        <line
          key={g}
          x1={0}
          x2={width}
          y1={height * g}
          y2={height * g}
          stroke="var(--line)"
          strokeDasharray="3 5"
        />
      ))}
      <polygon points={area} fill={`url(#${gradientId})`} />
      <polyline points={points} fill="none" stroke={color} strokeWidth={2} />
    </svg>
  );
}
