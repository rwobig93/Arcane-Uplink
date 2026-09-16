import "uplot/dist/uPlot.min.css";
import uPlot from "uplot";
import { useEffect, useRef } from "react";

const SERIES_PER_CHART = 6;
const RETAIN_POINTS = 3600; // 1h @ 1s tick, per spike step 3
const COLORS = ["#3fd0ff", "#b46bff", "#ff6b8b", "#ffd166", "#6dffb0", "#ff8c42"];

function makeInitialData(): uPlot.AlignedData {
  const x: number[] = [];
  const now = Math.floor(Date.now() / 1000);
  for (let i = RETAIN_POINTS; i > 0; i--) x.push(now - i);
  const seriesData = Array.from({ length: SERIES_PER_CHART }, (_, s) =>
    x.map((_, i) => 50 + 40 * Math.sin(i / 40 + s) + Math.random() * 4),
  );
  return [x, ...seriesData] as uPlot.AlignedData;
}

function ChartInstance({ id }: { id: number }) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const uplotRef = useRef<uPlot | null>(null);
  const dataRef = useRef<uPlot.AlignedData>(makeInitialData());

  useEffect(() => {
    if (!hostRef.current) return;

    const opts: uPlot.Options = {
      width: 300,
      height: 160,
      pxAlign: false,
      cursor: { show: false },
      legend: { show: false },
      scales: { x: { time: false } },
      axes: [{ show: false }, { show: false }],
      series: [
        {},
        ...Array.from({ length: SERIES_PER_CHART }, (_, s) => ({
          stroke: COLORS[s % COLORS.length],
          width: 1,
          points: { show: false },
        })),
      ],
    };

    const u = new uPlot(opts, dataRef.current, hostRef.current);
    uplotRef.current = u;

    const ro = new ResizeObserver(() => {
      const rect = hostRef.current!.getBoundingClientRect();
      u.setSize({ width: Math.max(50, rect.width), height: Math.max(50, rect.height) });
    });
    ro.observe(hostRef.current);

    const interval = setInterval(() => {
      const [x, ...series] = dataRef.current;
      const nextX = [...x.slice(1), (x[x.length - 1] as number) + 1];
      const nextSeries = series.map((s) => {
        const arr = s as number[];
        const last = arr[arr.length - 1] ?? 50;
        const next = Math.max(0, Math.min(100, last + (Math.random() - 0.5) * 6));
        return [...arr.slice(1), next];
      });
      dataRef.current = [nextX, ...nextSeries] as uPlot.AlignedData;
      u.setData(dataRef.current);
    }, 1000);

    return () => {
      clearInterval(interval);
      ro.disconnect();
      u.destroy();
    };
  }, [id]);

  return <div ref={hostRef} style={{ width: "100%", height: "100%" }} />;
}

// 8 uPlot chart instances x 6 series x 3600 retained points, per spike step 3.
export default function ChartsGrid() {
  return (
    <div className="charts-grid">
      {Array.from({ length: 8 }, (_, i) => (
        <div className="chart-cell" key={i}>
          <ChartInstance id={i} />
        </div>
      ))}
    </div>
  );
}
