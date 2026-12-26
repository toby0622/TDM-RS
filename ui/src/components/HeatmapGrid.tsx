import { memo, useMemo } from "react";

interface HeatmapGridProps {
  buckets: number[];
}

const BUCKET_META: Record<number, { label: string; color: string }> = {
  0: { label: "待抓取", color: "var(--cell-pending)" },
  1: { label: "傳輸中", color: "var(--accent)" },
  2: { label: "已完成", color: "var(--status-success)" },
  3: { label: "重試中", color: "var(--status-warning)" },
};

export const HeatmapGrid = memo(function HeatmapGrid({
  buckets,
}: HeatmapGridProps) {
  const { cells, doneCount, activeCount } = useMemo(() => {
    const arr = Array.from({ length: 64 }, (_, i) => buckets[i] ?? 0);
    let done = 0;
    let active = 0;
    for (const c of arr) {
      if (c === 2) done++;
      else if (c === 1) active++;
    }
    return { cells: arr, doneCount: done, activeCount: active };
  }, [buckets]);

  return (
    <div>
      <div className="mb-2 flex items-center justify-between">
        <span
          className="text-[12px] font-medium"
          style={{ color: "var(--fg-primary)" }}
        >
          分塊狀態（64 區塊）
        </span>
        <span
          className="tabular-nums text-[11px]"
          style={{ color: "var(--fg-muted)" }}
        >
          {doneCount}/64{activeCount > 0 ? ` · ${activeCount} 傳輸中` : ""}
        </span>
      </div>

      {/* Precision 16x4 Flat Geometric Matrix */}
      <div className="grid grid-cols-16 gap-[3px]">
        {cells.map((state, idx) => {
          const meta = BUCKET_META[state] ?? BUCKET_META[0];
          return (
            <div
              key={idx}
              title={`區塊 #${idx + 1} · ${meta.label}`}
              className="h-3 rounded-[2px] transition-colors duration-150"
              style={{ backgroundColor: meta.color }}
            />
          );
        })}
      </div>

      <div
        className="mt-2.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px]"
        style={{ color: "var(--fg-muted)" }}
      >
        {[
          { label: "完成", color: "var(--status-success)" },
          { label: "傳輸中", color: "var(--accent)" },
          { label: "重試", color: "var(--status-warning)" },
          { label: "待抓", color: "var(--cell-pending)" },
        ].map((item) => (
          <span key={item.label} className="inline-flex items-center gap-1.5">
            <span
              className="h-2 w-2 rounded-[2px]"
              style={{ backgroundColor: item.color }}
            />
            {item.label}
          </span>
        ))}
      </div>
    </div>
  );
});
