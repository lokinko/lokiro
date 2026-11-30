import { useState } from "react";

export interface DonutSlice {
  key: string;
  label: string;
  value: number;
  pct: number;
  color: string;
}

interface DonutChartProps {
  slices: DonutSlice[];
  centerValue: string;
  centerLabel: string;
  size?: number;
  strokeWidth?: number;
  activeKey?: string | null;
  onHoverKey?: (key: string | null) => void;
}

export function DonutChart({
  slices,
  centerValue,
  centerLabel,
  size = 148,
  strokeWidth = 22,
  activeKey,
  onHoverKey,
}: DonutChartProps) {
  const [internalHover, setInternalHover] = useState<string | null>(null);
  const hovered = activeKey !== undefined ? activeKey : internalHover;
  const setHover = (k: string | null) => {
    setInternalHover(k);
    onHoverKey?.(k);
  };

  const radius = (size - strokeWidth) / 2;
  const circumference = 2 * Math.PI * radius;
  const total = slices.reduce((sum, s) => sum + (s.value > 0 ? s.value : 0), 0);

  let cumulative = 0;
  const segments = slices
    .filter((s) => s.value > 0)
    .map((s) => {
      const frac = total > 0 ? s.value / total : 0;
      const dashLength = Math.max(0, frac * circumference - 1.5);
      const offset = -cumulative * circumference;
      cumulative += frac;
      return { ...s, dashLength, offset };
    });

  return (
    <div
      className="relative shrink-0 select-none"
      style={{ width: size, height: size }}
    >
      <svg
        width={size}
        height={size}
        viewBox={`0 0 ${size} ${size}`}
        className="-rotate-90"
      >
        <circle
          cx={size / 2}
          cy={size / 2}
          r={radius}
          fill="none"
          stroke="currentColor"
          strokeWidth={strokeWidth}
          className="text-zinc-200/70 dark:text-zinc-800/80"
        />
        {segments.map((seg) => {
          const isDimmed = hovered != null && hovered !== seg.key;
          const isActive = hovered === seg.key;
          return (
            <circle
              key={seg.key}
              cx={size / 2}
              cy={size / 2}
              r={radius}
              fill="none"
              stroke={seg.color}
              strokeWidth={isActive ? strokeWidth + 3 : strokeWidth}
              strokeDasharray={`${seg.dashLength} ${circumference}`}
              strokeDashoffset={seg.offset}
              strokeLinecap="butt"
              opacity={isDimmed ? 0.35 : 0.95}
              className="cursor-pointer transition-all duration-150"
              onMouseEnter={() => setHover(seg.key)}
              onMouseLeave={() => setHover(null)}
            />
          );
        })}
      </svg>
      <div className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center text-center px-2">
        <span className="text-sm font-bold tracking-tight text-zinc-900 dark:text-zinc-100">
          {centerValue}
        </span>
        <span className="mt-0.5 max-w-[84px] truncate text-[10px] font-medium text-zinc-500 dark:text-zinc-400">
          {centerLabel}
        </span>
      </div>
    </div>
  );
}
