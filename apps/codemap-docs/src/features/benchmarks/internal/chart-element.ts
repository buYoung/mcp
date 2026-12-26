import { buildLinePath, computePlotY } from "./chart-math";
import type { BenchmarkPayload } from "./types";

function chooseTokenScale(maxTokVal: number): { ceil: number; ticks: number[] } {
    if (maxTokVal <= 1500) return { ceil: 1500, ticks: [0, 500, 1000, 1500] };
    if (maxTokVal <= 2000) return { ceil: 2000, ticks: [0, 500, 1000, 1500, 2000] };
    if (maxTokVal <= 2500) return { ceil: 2500, ticks: [0, 500, 1000, 1500, 2000, 2500] };
    return { ceil: 3500, ticks: [0, 1000, 2000, 3000, 3500] };
}

class CodemapLineChart extends HTMLElement {
    #abort: AbortController | null = null;
    #hiddenSeries = new Set<string>();
    #activeEnv: { card: HTMLElement; band: HTMLButtonElement; panel: "acc" | "tok"; idx: number } | null = null;

    connectedCallback(): void {
        this.#abort?.abort();
        const controller = new AbortController();
        this.#abort = controller;
        const { signal } = controller;

        const raw = this.dataset.chart;
        if (!raw) return;
        const data = JSON.parse(raw) as BenchmarkPayload;

        let hoveredSeries: string | undefined;
        const syncHighlight = () => {
            const focused = this.querySelector<HTMLButtonElement>("[data-series-btn]:focus-visible");
            const id = hoveredSeries ?? focused?.dataset.seriesBtn;
            this.#syncHighlight(id && !this.#hiddenSeries.has(id) ? id : undefined);
        };
        const buttons = this.querySelectorAll<HTMLButtonElement>("[data-series-btn]");
        for (const btn of buttons) {
            const id = btn.dataset.seriesBtn ?? "";
            btn.addEventListener(
                "click",
                () => {
                    if (this.#hiddenSeries.has(id)) {
                        this.#hiddenSeries.delete(id);
                    } else if (this.#hiddenSeries.size < data.series.length - 1) {
                        this.#hiddenSeries.add(id);
                    }
                    btn.setAttribute("aria-pressed", String(!this.#hiddenSeries.has(id)));
                    this.#syncVisibility(data);
                    syncHighlight();
                },
                { signal },
            );
            btn.addEventListener(
                "pointerenter",
                (event) => {
                    if (event.pointerType === "touch") return;
                    hoveredSeries = id;
                    syncHighlight();
                },
                { signal },
            );
            btn.addEventListener(
                "pointerleave",
                () => {
                    hoveredSeries = undefined;
                    syncHighlight();
                },
                { signal },
            );
            btn.addEventListener("focus", syncHighlight, { signal });
            btn.addEventListener("blur", syncHighlight, { signal });
        }

        this.ownerDocument.addEventListener(
            "pointerdown",
            (event) => {
                if (this.#activeEnv && event.target !== this.#activeEnv.band) this.#clearTooltip();
            },
            { signal },
        );
        this.ownerDocument.addEventListener(
            "keydown",
            (event) => {
                if (event.key === "Escape") this.#clearTooltip();
            },
            { signal },
        );

        for (const panelName of ["acc", "tok"] as const) {
            const card = this.querySelector<HTMLElement>(`[data-chart-panel="${panelName}"]`);
            if (!card) continue;
            const bands = Array.from(card.querySelectorAll<HTMLButtonElement>("[data-env-band]"));
            for (const band of bands) {
                const idx = Number(band.dataset.envBand ?? "0");
                const show = () => {
                    if (this.#activeEnv?.band === band) return;
                    this.#clearTooltip();
                    this.#activeEnv = { card, band, panel: panelName, idx };
                    this.#renderTooltip(data);
                };
                const hide = () => {
                    if (this.#activeEnv?.band === band) this.#clearTooltip();
                };
                band.addEventListener(
                    "pointerenter",
                    (event) => {
                        if (event.pointerType !== "touch") show();
                    },
                    { signal },
                );
                band.addEventListener(
                    "pointerleave",
                    (event) => {
                        if (event.pointerType !== "touch" && !band.matches(":focus-visible")) hide();
                    },
                    { signal },
                );
                band.addEventListener("focus", show, { signal });
                band.addEventListener("click", show, { signal });
                band.addEventListener("blur", hide, { signal });
                band.addEventListener(
                    "keydown",
                    (event: KeyboardEvent) => {
                        if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey)
                            return;

                        if (event.key === "ArrowRight" && idx < bands.length - 1) {
                            event.preventDefault();
                            bands[idx + 1]?.focus();
                        } else if (event.key === "ArrowLeft" && idx > 0) {
                            event.preventDefault();
                            bands[idx - 1]?.focus();
                        }
                    },
                    { signal },
                );
            }
        }
    }

    disconnectedCallback(): void {
        this.#abort?.abort();
        this.#abort = null;
        this.#clearTooltip();
        this.#syncHighlight();
    }

    #syncHighlight(focusedId?: string): void {
        for (const group of this.querySelectorAll<SVGGElement>(".series-group")) {
            const id = group.dataset.seriesId;
            group.classList.toggle("is-dimmed", focusedId !== undefined && focusedId !== id);
            group.classList.toggle("is-focused", focusedId === id);
        }
    }

    #syncVisibility(data: BenchmarkPayload): void {
        const visible = data.series.filter((s) => !this.#hiddenSeries.has(s.id));
        const tokValues = visible.flatMap((s) => s.tok).filter((v): v is number => v !== null);
        const maxTokVal = Math.max(...tokValues, 500);
        const { ceil: tokCeil, ticks: tokTicks } = chooseTokenScale(maxTokVal);

        const tokGrid = this.querySelector<SVGGElement>('[data-grid-group="tok"]');
        if (tokGrid) {
            const svgNS = "http://www.w3.org/2000/svg";
            tokGrid.replaceChildren();
            tokTicks.forEach((t, idx) => {
                const y = computePlotY(t, 0, tokCeil, data.padTop, data.plotH);
                const g = document.createElementNS(svgNS, "g");
                const line = document.createElementNS(svgNS, "line");
                line.setAttribute("class", idx === 0 ? "axis-line" : "grid-line");
                line.setAttribute("x1", String(data.padLeft));
                line.setAttribute("y1", y.toFixed(1));
                line.setAttribute("x2", String(data.svgW - data.padRight));
                line.setAttribute("y2", y.toFixed(1));
                const txt = document.createElementNS(svgNS, "text");
                txt.setAttribute("class", "axis-label");
                txt.setAttribute("x", String(data.padLeft - 8));
                txt.setAttribute("y", (y + 3.5).toFixed(1));
                txt.setAttribute("text-anchor", "end");
                txt.textContent = t === 0 ? "0" : `${t.toLocaleString("en-US")}k`;
                g.append(line, txt);
                tokGrid.append(g);
            });
        }

        for (const panelName of ["acc", "tok"] as const) {
            const container = this.querySelector<SVGGElement>(`[data-lines-group="${panelName}"]`);
            if (!container) continue;
            for (const s of data.series) {
                const g = container.querySelector<SVGGElement>(`[data-series-id="${s.id}"]`);
                if (!g) continue;
                const isHidden = this.#hiddenSeries.has(s.id);
                g.toggleAttribute("hidden", isHidden);
                if (!isHidden && panelName === "tok") {
                    const path = g.querySelector<SVGPathElement>("path.series-line");
                    const pathD = buildLinePath(s.tok, data.xCoords, 0, tokCeil, data.padTop, data.plotH);
                    if (path) {
                        path.setAttribute("d", pathD);
                    }
                    const circles = g.querySelectorAll<SVGCircleElement>("circle.series-point");
                    for (const circle of circles) {
                        const ei = Number(circle.dataset.envIdx ?? "-1");
                        const val = s.tok[ei];
                        if (val !== null && val !== undefined) {
                            const y = computePlotY(val, 0, tokCeil, data.padTop, data.plotH);
                            circle.setAttribute("cy", y.toFixed(1));
                        }
                    }
                }
            }
        }

        this.#renderTooltip(data);
    }

    #renderTooltip(data: BenchmarkPayload): void {
        if (!this.#activeEnv) return;
        const { card, band, panel: panelName, idx } = this.#activeEnv;
        const line = card.querySelector<SVGLineElement>("[data-hover-line]");
        const tip = card.querySelector<HTMLElement>("[data-tooltip]");
        if (!line || !tip) return;

        const x = data.xCoords[idx];
        line.setAttribute("x1", x.toFixed(1));
        line.setAttribute("x2", x.toFixed(1));
        line.classList.add("is-visible");

        for (const pt of card.querySelectorAll<SVGCircleElement>(".series-point")) {
            pt.classList.toggle("is-active", Number(pt.dataset.envIdx) === idx);
        }

        const visible = data.series
            .filter((s) => {
                if (this.#hiddenSeries.has(s.id)) return false;
                const val = panelName === "acc" ? s.acc[idx] : s.tok[idx];
                return val !== null && val !== undefined;
            })
            .sort((a, b) => {
                const av = (panelName === "acc" ? a.acc[idx] : a.tok[idx]) as number;
                const bv = (panelName === "acc" ? b.acc[idx] : b.tok[idx]) as number;
                return panelName === "acc" ? bv - av : av - bv;
            });

        tip.replaceChildren();
        const heading = document.createElement("div");
        heading.className = "bench-tip-env";
        heading.textContent = data.envs[idx];
        tip.append(heading);

        if (visible.length === 0) {
            const empty = document.createElement("div");
            empty.className = "bench-tip-row";
            empty.textContent = "—";
            tip.append(empty);
        } else {
            for (const s of visible) {
                const row = document.createElement("div");
                row.className = s.primary ? "bench-tip-row is-primary" : "bench-tip-row";
                const dot = document.createElement("span");
                dot.className = "bench-tip-dot";
                if (s.marker === "hollow") {
                    dot.classList.add("is-hollow");
                    dot.style.borderColor = s.color;
                } else {
                    dot.style.background = s.color;
                }
                const name = document.createElement("span");
                name.className = "bench-tip-name";
                name.textContent = s.label;
                const val = document.createElement("span");
                val.className = "bench-tip-val";
                val.textContent = (panelName === "acc" ? s.accDetail[idx] : s.tokDetail[idx]) ?? "";
                row.append(dot, name, val);
                tip.append(row);
            }
        }

        const count = data.envs.length;
        const alignLeft = idx < count / 3;
        const alignRight = idx >= (count * 2) / 3;
        tip.classList.toggle("align-right", alignRight);
        tip.classList.toggle("align-center", !alignLeft && !alignRight);
        tip.classList.toggle("align-left", alignLeft);
        tip.hidden = false;
        band.setAttribute("aria-describedby", tip.id);
    }

    #clearTooltip(): void {
        if (!this.#activeEnv) return;
        const { band, card } = this.#activeEnv;
        this.#activeEnv = null;
        band.removeAttribute("aria-describedby");
        const line = card.querySelector<SVGLineElement>("[data-hover-line]");
        const tip = card.querySelector<HTMLElement>("[data-tooltip]");
        line?.classList.remove("is-visible");
        if (tip) tip.hidden = true;
        for (const pt of card.querySelectorAll<SVGCircleElement>(".series-point")) {
            pt.classList.remove("is-active");
        }
    }
}

export function mountBenchmarkCharts(): void {
    if (!customElements.get("codemap-line-chart")) {
        customElements.define("codemap-line-chart", CodemapLineChart);
    }
}
