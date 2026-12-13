export type IconName =
  | "market"
  | "product"
  | "data"
  | "strategy"
  | "backtest"
  | "optimize"
  | "trading"
  | "shield"
  | "settings"
  | "check"
  | "refresh"
  | "logo"
  | "search"
  | "plus"
  | "sun"
  | "moon"
  | "close"
  | "menu"
  | "panel"
  | "bolt"
  | "layers"
  | "keyboard"
  | "arrowUp"
  | "arrowDown";

/** 统一线性图标，stroke 跟随 currentColor，避免引入图标库。
 *  size 以 12.5px 设计基准换算为 rem，跟随根字号/DPI 一起缩放。 */
export function Icon({ name, size = 18 }: { name: IconName; size?: number }) {
  const side = `${(size / 12.5).toFixed(3)}rem`;
  return (
    <svg
      className="icon"
      style={{ width: side, height: side }}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.7}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      {PATHS[name]}
    </svg>
  );
}

const PATHS: Record<IconName, JSX.Element> = {
  market: (
    <>
      <path d="M3 3v18h18" />
      <path d="M7 14.5l4-4.5 3 3 5-6" />
    </>
  ),
  data: (
    <>
      <ellipse cx="12" cy="5" rx="8" ry="3" />
      <path d="M4 5v14c0 1.7 3.6 3 8 3s8-1.3 8-3V5" />
      <path d="M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3" />
    </>
  ),
  product: (
    <>
      <path d="M3 7.5 12 3l9 4.5-9 4.5z" />
      <path d="M3 12.5 12 17l9-4.5" />
      <path d="M3 17 12 21.5 21 17" />
    </>
  ),
  strategy: (
    <>
      <path d="M8 6L2 12l6 6" />
      <path d="M16 6l6 6-6 6" />
      <path d="M13.5 4l-3 16" />
    </>
  ),
  backtest: (
    <>
      <circle cx="12" cy="12" r="9" />
      <path d="M10 8.4l5.4 3.6L10 15.6z" />
    </>
  ),
  optimize: (
    <>
      <path d="M4 21v-7M4 10V3M12 21v-9M12 8V3M20 21v-5M20 12V3" />
      <path d="M1.5 14h5M9.5 8h5M17.5 16h5" />
    </>
  ),
  trading: (
    <>
      <path d="M7 4v1.5M7 17.5V19M4.5 5.5h5v12h-5z" />
      <path d="M17 4v2.5M17 15.5V17M14.5 6.5h5v9h-5z" />
    </>
  ),
  shield: (
    <>
      <path d="M12 3l7.5 2.6v6c0 4.5-3.1 7.8-7.5 9.4-4.4-1.6-7.5-4.9-7.5-9.4v-6z" />
      <path d="M8.8 12l2.3 2.3 4.1-4.3" />
    </>
  ),
  settings: (
    <>
      <circle cx="12" cy="12" r="3" />
      <path d="M12 2v3M12 19v3M4.2 4.2l2.1 2.1M17.7 17.7l2.1 2.1M2 12h3M19 12h3M4.2 19.8l2.1-2.1M17.7 6.3l2.1-2.1" />
    </>
  ),
  check: <path d="M4 12.5l5 5L20 6.5" />,
  plus: <path d="M12 5v14M5 12h14" />,
  refresh: (
    <>
      <path d="M20 11a8 8 0 1 0-2.3 6.3" />
      <path d="M20 4v7h-7" />
    </>
  ),
  logo: (
    <>
      <path d="M5 7v3M5 16v3M2.8 10h4.4v6H2.8z" />
      <path d="M12 4v2.5M12 15.5V18M9.8 6.5h4.4v9H9.8z" />
      <path d="M19 8v2.5M19 17.5V20M16.8 10.5h4.4v7h-4.4z" />
    </>
  ),
  search: (
    <>
      <circle cx="11" cy="11" r="7" />
      <path d="M16.5 16.5 21 21" />
    </>
  ),
  sun: (
    <>
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v2M12 20v2M4.2 4.2l1.4 1.4M18.4 18.4l1.4 1.4M2 12h2M20 12h2M4.2 19.8l1.4-1.4M18.4 5.6l1.4-1.4" />
    </>
  ),
  moon: <path d="M20 14.5A8.5 8.5 0 1 1 9.5 4a7 7 0 0 0 10.5 10.5z" />,
  close: <path d="M6 6l12 12M18 6 6 18" />,
  menu: <path d="M4 6h16M4 12h16M4 18h16" />,
  panel: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2" />
      <path d="M9 4v16" />
    </>
  ),
  bolt: <path d="M13 2 4 14h6l-1 8 9-12h-6z" />,
  layers: (
    <>
      <path d="M12 3 3 7.5 12 12l9-4.5z" />
      <path d="M3 12.5 12 17l9-4.5" />
    </>
  ),
  keyboard: (
    <>
      <rect x="2" y="6" width="20" height="12" rx="2" />
      <path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10" />
    </>
  ),
  arrowUp: <path d="M12 19V5M6 11l6-6 6 6" />,
  arrowDown: <path d="M12 5v14M18 13l-6 6-6-6" />,
};
