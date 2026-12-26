import { bindCopyButtons, bindRovingTablist } from "@shared/ui";
import { renderInspectorStream, renderTomlLines } from "./dom-renderer";
import { readPlaygroundForm, resetSingleSetting, writePlaygroundForm } from "./form-codec";
import { DEFAULT_STATE, PRESETS } from "./i18n";
import { buildTomlConfig } from "./toml-builder";
import { simulateToolOutputs } from "./tool-simulator";
import type { PgLocale, PgState, PgUiLabels, ToolRender } from "./types";

function selectTab(root: HTMLElement, attr: string, value: string, panel: HTMLElement): void {
    for (const tab of root.querySelectorAll<HTMLButtonElement>(`[${attr}]`)) {
        const active = tab.getAttribute(attr) === value;
        if (tab.getAttribute("aria-selected") !== String(active)) {
            tab.setAttribute("aria-selected", String(active));
            tab.tabIndex = active ? 0 : -1;
        }
        if (active) {
            tab.id = `${panel.id}-${value}`;
            panel.setAttribute("aria-labelledby", tab.id);
        }
    }
}

function revealInPane(pane: HTMLElement, target: HTMLElement, inset = 0): void {
    if (pane.scrollHeight <= pane.clientHeight) return;
    const bounds = pane.getBoundingClientRect();
    const { top, bottom, height } = target.getBoundingClientRect();
    if (top < bounds.top + inset || bottom > bounds.bottom) {
        pane.scrollTop += top - bounds.top - Math.max(inset, (bounds.height - height) / 2);
    }
}

export function mountConfigPlayground(): void {
    if (customElements.get("codemap-config-playground")) return;

    class CodemapConfigPlayground extends HTMLElement {
        #locale!: PgLocale;
        #ui!: PgUiLabels;
        #form!: HTMLFormElement;
        #settings!: HTMLElement;
        #filter!: HTMLInputElement;
        #panel!: HTMLElement;
        #emptyFilter!: HTMLElement;
        #toml!: HTMLElement;
        #telemetry!: HTMLElement;
        #tomlMode: "diff" | "full" = "diff";
        #selectedCat = "all";
        #selectedTab = "all";
        #viewMode: "output" | "diff" = "diff";
        #changedToolsOnly = false;
        #baselineOutputs = new Map<string, ToolRender>();
        #spotlightTimer?: number;

        connectedCallback(): void {
            const raw = this.dataset.pg;
            if (!raw || this.#form) return;
            const form = this.querySelector<HTMLFormElement>("[data-pg-form]");
            const settings = this.querySelector<HTMLElement>("#pg-settings");
            const filter = this.querySelector<HTMLInputElement>("[data-key-filter]");
            const emptyFilter = this.querySelector<HTMLElement>("[data-empty-filter]");
            const panel = this.querySelector<HTMLElement>("[data-outputs-panel]");
            const toml = this.querySelector<HTMLElement>("[data-toml-out]");
            const telemetry = this.querySelector<HTMLElement>("[data-telemetry]");
            if (!form || !settings || !filter || !emptyFilter || !panel || !toml || !telemetry) return;

            const parsed = JSON.parse(raw) as { locale: PgLocale; ui: PgUiLabels };
            this.#locale = parsed.locale;
            this.#ui = parsed.ui;
            this.#form = form;
            this.#settings = settings;
            this.#filter = filter;
            this.#emptyFilter = emptyFilter;
            this.#panel = panel;
            this.#toml = toml;
            this.#telemetry = telemetry;
            for (const item of simulateToolOutputs(DEFAULT_STATE, this.#locale)) {
                this.#baselineOutputs.set(item.id, item);
            }
            this.#bindSettings();
            this.#bindViews();
            bindCopyButtons(this, "[data-toml-out]", {
                copied: this.#ui.copiedMsg,
                failed: this.#ui.copyFailedMsg,
            });
            this.#selectCategory("all");
            this.#selectTool("all");
            this.#render();
        }

        #selectCategory(category: string): void {
            this.#selectedCat = category;
            selectTab(this, "data-cat-btn", category, this.#settings);
            this.#applySettingFilters();
        }

        #selectTool(toolId: string, changedOnly = false): void {
            this.#selectedTab = toolId;
            this.#changedToolsOnly = changedOnly;
            this.querySelector("[data-changed-only]")?.setAttribute("aria-pressed", String(changedOnly));
            selectTab(this, "data-tool-tab", toolId, this.#panel);
            this.#panel.scrollTop = 0;
        }

        #spotlightTool(toolId: string): void {
            const card = this.#panel.querySelector<HTMLElement>(`[data-tool-card="${toolId}"]`);
            if (!card) return;
            revealInPane(this.#panel, card);
            card.classList.add("is-spotlight");
            window.clearTimeout(this.#spotlightTimer);
            this.#spotlightTimer = window.setTimeout(() => card.classList.remove("is-spotlight"), 900);
        }

        #applyPreset(key: string): void {
            writePlaygroundForm(this.#form, { ...DEFAULT_STATE, ...PRESETS[key] });
            this.#filter.value = "";
            this.#selectCategory("all");
            this.#selectTool("all");
            const changed = this.#render();
            const firstRow = this.#form.querySelector<HTMLElement>(".wb-row.is-modified");
            if (firstRow) {
                const heading = firstRow.parentElement?.querySelector<HTMLElement>(".wb-group-hdr");
                revealInPane(this.#settings, firstRow, heading?.offsetHeight);
            }
            const firstTool = changed.values().next().value;
            if (firstTool) this.#spotlightTool(firstTool);
        }

        #bindSettings(): void {
            this.#form.addEventListener("submit", (event) => event.preventDefault());
            this.#form.addEventListener("change", ({ target }) => {
                if (!(target instanceof Element)) return;
                const row = target.closest<HTMLElement>("[data-setting]");
                const affected = row?.dataset.affectedTools?.split(",").filter(Boolean) ?? [];
                if (affected.length && this.#selectedTab !== "all" && !affected.includes(this.#selectedTab)) {
                    this.#selectTool(affected[0]);
                }
                const changed = this.#render();
                const tool =
                    this.#selectedTab === "all"
                        ? (affected.find((id) => changed.has(id)) ?? affected[0])
                        : this.#selectedTab;
                if (tool && affected.length) this.#spotlightTool(tool);
            });

            for (const button of this.querySelectorAll<HTMLButtonElement>("[data-reset-row]")) {
                button.addEventListener("click", () => {
                    const key = button.dataset.resetRow;
                    if (!key || !Object.hasOwn(DEFAULT_STATE, key)) return;
                    resetSingleSetting(this.#form, key as keyof PgState, DEFAULT_STATE);
                    const row = button.closest("[data-setting]");
                    const control =
                        row?.querySelector<HTMLElement>("input:checked, select") ??
                        row?.querySelector<HTMLInputElement>("input");
                    control?.focus({ preventScroll: true });
                    this.#render();
                });
            }

            for (const button of this.querySelectorAll<HTMLButtonElement>("[data-jump-tool]")) {
                button.addEventListener("click", () => {
                    const tool = button.dataset.jumpTool;
                    if (!tool) return;
                    this.#selectTool(tool);
                    this.#render();
                    this.#spotlightTool(tool);
                    this.#panel.focus({ preventScroll: true });
                    this.#panel.scrollIntoView({ block: "nearest" });
                });
            }

            for (const button of this.querySelectorAll<HTMLButtonElement>("[data-preset]")) {
                button.addEventListener("click", () => this.#applyPreset(button.dataset.preset ?? "default"));
            }
            this.querySelector("[data-reset]")?.addEventListener("click", () => this.#applyPreset("default"));
            this.#filter.addEventListener("input", () => this.#applySettingFilters());
            bindRovingTablist(
                this,
                "[data-cat-btn]",
                (tab) => tab.dataset.catBtn ?? "all",
                (cat) => this.#selectCategory(cat),
            );
        }

        #bindViews(): void {
            const tomlModes = this.querySelectorAll<HTMLButtonElement>("[data-toml-mode]");
            for (const button of tomlModes) {
                button.addEventListener("click", () => {
                    this.#tomlMode = button.dataset.tomlMode === "full" ? "full" : "diff";
                    for (const mode of tomlModes) mode.setAttribute("aria-pressed", String(mode === button));
                    this.#renderToml(readPlaygroundForm(this.#form));
                });
            }
            const expand = this.querySelector<HTMLButtonElement>("[data-toml-expand]");
            const dock = this.querySelector<HTMLElement>("[data-toml-dock]");
            expand?.addEventListener("click", () => {
                if (!dock) return;
                const expanded = dock.classList.toggle("is-expanded");
                expand.setAttribute("aria-expanded", String(expanded));
                expand.textContent = expanded ? this.#ui.collapseToml : this.#ui.expandToml;
            });

            const views = this.querySelectorAll<HTMLButtonElement>("[data-view-mode]");
            for (const button of views) {
                button.addEventListener("click", () => {
                    this.#viewMode = button.dataset.viewMode === "output" ? "output" : "diff";
                    for (const mode of views) mode.setAttribute("aria-pressed", String(mode === button));
                    this.#render();
                });
            }
            this.querySelector("[data-changed-only]")?.addEventListener("click", () => {
                this.#selectTool("all", !this.#changedToolsOnly);
                this.#render();
            });
            bindRovingTablist(
                this,
                "[data-tool-tab]",
                (tab) => tab.dataset.toolTab ?? "all",
                (toolId) => {
                    this.#selectTool(toolId);
                    this.#render();
                },
            );
        }

        #applySettingFilters(): void {
            const query = this.#filter.value.trim().toLowerCase();
            let anyVisible = false;
            for (const group of this.#form.querySelectorAll<HTMLElement>("[data-cat-group]")) {
                const matches = this.#selectedCat === "all" || this.#selectedCat === group.dataset.catGroup;
                let groupVisible = false;
                for (const row of group.querySelectorAll<HTMLElement>("[data-setting]")) {
                    const text = `${row.dataset.keywords} ${row.textContent}`.toLowerCase();
                    row.hidden = !matches || !text.includes(query);
                    if (!row.hidden) groupVisible = true;
                }
                group.hidden = !groupVisible;
                if (groupVisible) anyVisible = true;
            }
            this.#emptyFilter.hidden = anyVisible;
            this.#settings.scrollTop = 0;
        }

        #renderToml(state: PgState): Set<string> {
            const { lines, modifiedKeys } = buildTomlConfig(state, DEFAULT_STATE, this.#locale, this.#tomlMode);
            renderTomlLines(this.#toml, lines);
            return modifiedKeys;
        }

        #render(): Set<string> {
            const state = readPlaygroundForm(this.#form);
            const modifiedKeys = this.#renderToml(state);
            for (const row of this.#form.querySelectorAll<HTMLElement>("[data-setting]")) {
                row.classList.toggle("is-modified", modifiedKeys.has(row.dataset.setting ?? ""));
            }
            for (const button of this.querySelectorAll<HTMLButtonElement>("[data-preset]")) {
                const preset = PRESETS[button.dataset.preset ?? "default"];
                const keys = Object.keys(preset) as (keyof PgState)[];
                const active =
                    keys.every((key) => JSON.stringify(preset[key]) === JSON.stringify(state[key])) &&
                    [...modifiedKeys].every((key) => key in preset);
                button.setAttribute("aria-pressed", String(active));
            }

            const outputs = simulateToolOutputs(state, this.#locale);
            const changedSet = new Set<string>();
            const byteDeltas = new Map<string, number>();
            const encoder = new TextEncoder();
            for (const item of outputs) {
                const base = this.#baselineOutputs.get(item.id);
                if (!base) continue;
                const current = item.lines.join("\n");
                const original = base.lines.join("\n");
                byteDeltas.set(item.id, encoder.encode(current).length - encoder.encode(original).length);
                if (current !== original || JSON.stringify(base.params) !== JSON.stringify(item.params)) {
                    changedSet.add(item.id);
                }
            }

            const telemetry = this.#telemetry;
            const status =
                modifiedKeys.size === 0
                    ? this.#ui.defaultBadge
                    : this.#ui.statusFmt
                          .replace("{m}", String(modifiedKeys.size))
                          .replace("{t}", String(changedSet.size));
            if (telemetry.textContent !== status) telemetry.textContent = status;
            telemetry.classList.toggle("is-active", modifiedKeys.size > 0);
            for (const tab of this.querySelectorAll<HTMLButtonElement>("[data-tool-tab]")) {
                const id = tab.dataset.toolTab ?? "all";
                tab.classList.toggle("has-diff", changedSet.has(id));
                const delta = byteDeltas.get(id) ?? 0;
                tab.title = delta ? `${id} (${delta < 0 ? delta : `+${delta}`} B)` : "";
            }

            const tools = outputs.filter(({ id }) => {
                if (this.#selectedTab !== "all") return id === this.#selectedTab;
                return !this.#changedToolsOnly || changedSet.has(id);
            });
            tools.sort((a, b) => Number(changedSet.has(b.id)) - Number(changedSet.has(a.id)));
            renderInspectorStream(this.#panel, {
                tools,
                baselineOutputs: this.#baselineOutputs,
                changedSet,
                byteDeltas,
                viewMode: this.#viewMode,
                ui: this.#ui,
            });
            return changedSet;
        }
    }

    customElements.define("codemap-config-playground", CodemapConfigPlayground);
}
