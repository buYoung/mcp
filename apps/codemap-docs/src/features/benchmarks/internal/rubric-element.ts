import { RUBRIC_QUESTION_IDS, type RubricQuestionId, type RubricRepo, type RubricTermId } from "./rubric-types";

const TERM_TO_POPOVER: Record<RubricTermId, string> = {
    core: "bench-rubric-core",
    extended: "bench-rubric-extended",
};

function matchTerm(text: string | null): RubricTermId | null {
    const trimmed = (text ?? "").trim();
    if (trimmed === "Core") return "core";
    if (trimmed === "Extended") return "extended";
    return null;
}

function matchQuestionSlug(text: string | null | undefined): RubricQuestionId | null {
    const trimmed = (text ?? "").trim();
    for (const slug of RUBRIC_QUESTION_IDS) {
        if (trimmed === slug) return slug;
    }
    return null;
}

function findEnclosingQuestionSlug(el: Element): RubricQuestionId | null {
    let li = el.closest("li");
    while (li) {
        const leadingCode = li.querySelector<HTMLElement>(
            ":scope > strong > code, :scope > p > strong > code, :scope > code",
        );
        const slug = matchQuestionSlug(leadingCode?.textContent);
        if (slug) return slug;
        li = li.parentElement?.closest("li") ?? null;
    }
    return null;
}

function findPrecedingQuestionSlug(container: Element, target: Element): RubricQuestionId | null {
    const headings = Array.from(container.querySelectorAll<HTMLElement>("h2, h3, h4"));
    let nearest: HTMLElement | null = null;
    for (const heading of headings) {
        const rel = heading.compareDocumentPosition(target);
        if (rel & Node.DOCUMENT_POSITION_FOLLOWING) {
            nearest = heading;
        } else {
            break;
        }
    }
    if (!nearest) return null;
    return (
        matchQuestionSlug(nearest.id) ??
        matchQuestionSlug(nearest.querySelector("code")?.textContent) ??
        matchQuestionSlug(nearest.textContent)
    );
}

function matchHeadingRepo(text: string | null | undefined): RubricRepo | null {
    const value = text ?? "";
    const hasGrafana = /\bgrafana\b/i.test(value);
    const hasZed = /\bzed\b/i.test(value);
    if (hasGrafana && !hasZed) return "grafana";
    if (hasZed && !hasGrafana) return "zed";
    return null;
}

function findPrecedingRepo(container: Element, target: Element): RubricRepo | null {
    const headings = Array.from(container.querySelectorAll<HTMLElement>("h2, h3, h4"));
    const stack: Array<{ level: number; text: string }> = [];
    for (const heading of headings) {
        const rel = heading.compareDocumentPosition(target);
        if (!(rel & Node.DOCUMENT_POSITION_FOLLOWING)) break;
        const level = Number(heading.tagName[1]);
        while (stack.length > 0 && stack[stack.length - 1].level >= level) {
            stack.pop();
        }
        stack.push({ level, text: heading.textContent ?? "" });
    }
    for (let i = stack.length - 1; i >= 0; i--) {
        const repo = matchHeadingRepo(stack[i].text);
        if (repo) return repo;
    }
    return null;
}

function createTriggerButton(
    term: RubricTermId,
    label: string,
    variant: "inline" | "th",
    questionId: RubricQuestionId | null,
    repo: RubricRepo | null,
): HTMLButtonElement {
    const popoverId = TERM_TO_POPOVER[term];
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = `bench-rubric-trigger bench-rubric-trigger--${variant}`;
    btn.dataset.rubricTrigger = term;
    if (questionId) {
        btn.dataset.rubricQuestion = questionId;
    } else if (repo) {
        btn.dataset.rubricRepo = repo;
    }
    btn.setAttribute("popovertarget", popoverId);
    btn.setAttribute("aria-controls", popoverId);
    btn.setAttribute("aria-expanded", "false");
    btn.textContent = label;
    return btn;
}

class CodemapBenchRubric extends HTMLElement {
    #abort: AbortController | null = null;
    #activeTrigger = new Map<HTMLElement, HTMLButtonElement>();
    #pendingTrigger = new Map<HTMLElement, HTMLButtonElement>();
    #tablistObservers = new Map<HTMLElement, IntersectionObserver>();

    connectedCallback(): void {
        this.#abort?.abort();
        this.#disconnectTablistObservers();
        const controller = new AbortController();
        this.#abort = controller;
        const { signal } = controller;

        const container = this.closest(".sl-markdown-content");
        if (!container) return;

        this.#enhanceContentTerms(container);

        const popovers = Array.from(this.querySelectorAll<HTMLElement>("[data-rubric-popover]"));
        const byId = new Map<string, HTMLElement>();
        for (const popover of popovers) {
            if (popover.id) byId.set(popover.id, popover);
            this.#bindPopoverTabs(popover, signal);

            const closeBtn = popover.querySelector<HTMLButtonElement>(".bench-rubric-popover-close");
            closeBtn?.addEventListener(
                "click",
                () => {
                    const prev = this.#activeTrigger.get(popover);
                    if (prev) {
                        queueMicrotask(() => prev.focus());
                    }
                },
                { signal },
            );
            popover.addEventListener(
                "toggle",
                (event) => {
                    const toggleEvent = event as ToggleEvent;
                    if (toggleEvent.newState === "open") {
                        const trigger =
                            this.#pendingTrigger.get(popover) ??
                            (document.activeElement instanceof HTMLButtonElement &&
                            document.activeElement.dataset.rubricTrigger
                                ? document.activeElement
                                : null);
                        this.#pendingTrigger.delete(popover);
                        if (trigger) {
                            this.#applyTriggerScope(popover, trigger);
                            this.#setActiveTrigger(popover, trigger);
                            this.#positionPopover(popover, trigger);
                        }
                    } else {
                        this.#pendingTrigger.delete(popover);
                        this.#disconnectTablistObserver(popover);
                        const prev = this.#activeTrigger.get(popover);
                        if (prev) {
                            prev.setAttribute("aria-expanded", "false");
                            this.#activeTrigger.delete(popover);
                        }
                    }
                },
                { signal },
            );
        }

        container.addEventListener(
            "click",
            (event) => {
                const target = event.target;
                if (!(target instanceof Element)) return;
                const btn = target.closest<HTMLButtonElement>("[data-rubric-trigger]");
                if (!btn) return;

                const popoverId = btn.getAttribute("popovertarget") ?? "";
                const popover = byId.get(popoverId);
                if (!popover) return;

                const isOpen = popover.matches(":popover-open");
                const currentTrigger = this.#activeTrigger.get(popover);
                if (isOpen && currentTrigger && currentTrigger !== btn) {
                    event.preventDefault();
                    this.#applyTriggerScope(popover, btn);
                    this.#setActiveTrigger(popover, btn);
                    this.#positionPopover(popover, btn);
                    return;
                }

                if (!isOpen) {
                    this.#applyTriggerScope(popover, btn);
                    this.#pendingTrigger.set(popover, btn);
                }
            },
            { signal },
        );

        const syncOpenPositions = (event?: Event) => {
            if (event?.type === "scroll" && event.target instanceof Node && this.contains(event.target)) {
                return;
            }
            for (const [popover, trigger] of this.#activeTrigger.entries()) {
                if (popover.matches(":popover-open")) {
                    this.#positionPopover(popover, trigger);
                }
            }
        };

        window.addEventListener("resize", syncOpenPositions, { passive: true, signal });
        window.addEventListener("scroll", syncOpenPositions, { passive: true, capture: true, signal });
    }

    disconnectedCallback(): void {
        this.#abort?.abort();
        this.#abort = null;
        this.#disconnectTablistObservers();
        this.#activeTrigger.clear();
        this.#pendingTrigger.clear();
    }

    #disconnectTablistObserver(popover: HTMLElement): void {
        const observer = this.#tablistObservers.get(popover);
        if (observer) {
            observer.disconnect();
            this.#tablistObservers.delete(popover);
        }
    }

    #disconnectTablistObservers(): void {
        for (const observer of this.#tablistObservers.values()) {
            observer.disconnect();
        }
        this.#tablistObservers.clear();
    }

    #refreshTablistAffordance(popover: HTMLElement, tablist: HTMLElement): void {
        this.#disconnectTablistObserver(popover);
        tablist.classList.remove("more-start", "more-end");

        if (typeof CSS !== "undefined" && CSS.supports("animation-timeline", "scroll()")) {
            return;
        }
        if (typeof IntersectionObserver === "undefined") {
            return;
        }

        const visibleTabs = Array.from(tablist.querySelectorAll<HTMLButtonElement>("[data-rubric-tab]")).filter(
            (tab) => !tab.hidden,
        );
        if (visibleTabs.length === 0) return;

        const firstTab = visibleTabs[0];
        const lastTab = visibleTabs[visibleTabs.length - 1];
        const observer = new IntersectionObserver(
            (entries) => {
                for (const entry of entries) {
                    if (entry.target === firstTab) {
                        tablist.classList.toggle("more-start", !entry.isIntersecting);
                    }
                    if (entry.target === lastTab) {
                        tablist.classList.toggle("more-end", !entry.isIntersecting);
                    }
                }
            },
            { root: tablist, threshold: 1, rootMargin: "1px" },
        );
        observer.observe(firstTab);
        if (lastTab !== firstTab) {
            observer.observe(lastTab);
        }
        this.#tablistObservers.set(popover, observer);
    }

    #selectRepo(popover: HTMLElement, repo: string): void {
        const repoBtns = Array.from(popover.querySelectorAll<HTMLButtonElement>("[data-rubric-repo-btn]"));
        for (const btn of repoBtns) {
            btn.setAttribute("aria-pressed", btn.dataset.rubricRepoBtn === repo ? "true" : "false");
        }

        const tabs = Array.from(popover.querySelectorAll<HTMLButtonElement>("[data-rubric-tab]"));
        const hasRepoMatch = tabs.some((tab) => tab.dataset.rubricTabRepo === repo);
        for (const tab of tabs) {
            tab.hidden = hasRepoMatch && tab.dataset.rubricTabRepo !== repo;
        }

        const firstTab = tabs.find((tab) => !tab.hidden) ?? tabs[0];
        const targetId = firstTab?.dataset.rubricTab ?? RUBRIC_QUESTION_IDS[0];
        this.#selectQuestion(popover, targetId, false);

        const tablist = popover.querySelector<HTMLElement>(".bench-rubric-tablist");
        if (tablist) {
            tablist.scrollLeft = 0;
            this.#refreshTablistAffordance(popover, tablist);
        }
        popover.scrollTop = 0;
    }

    #applyTriggerScope(popover: HTMLElement, trigger: HTMLButtonElement): void {
        const titleEl = popover.querySelector<HTMLElement>(".bench-rubric-popover-title");
        const defaultTitle = titleEl?.dataset.defaultTitle ?? titleEl?.textContent ?? "";
        const questionId = matchQuestionSlug(trigger.dataset.rubricQuestion);
        const tablist = popover.querySelector<HTMLElement>(".bench-rubric-tablist");

        if (questionId) {
            popover.dataset.rubricScope = "single";
            this.#disconnectTablistObserver(popover);
            tablist?.classList.remove("more-start", "more-end");
            const panel = this.#selectQuestion(popover, questionId, false);
            if (titleEl) {
                titleEl.textContent = panel?.dataset.singleTitle ?? defaultTitle;
            }
        } else {
            popover.dataset.rubricScope = "all";
            const repoBtns = Array.from(popover.querySelectorAll<HTMLButtonElement>("[data-rubric-repo-btn]"));
            if (repoBtns.length > 0) {
                const requestedRepo = trigger.dataset.rubricRepo;
                const hasRequestedRepo = Boolean(
                    requestedRepo && repoBtns.some((btn) => btn.dataset.rubricRepoBtn === requestedRepo),
                );
                const targetRepo = (hasRequestedRepo ? requestedRepo : repoBtns[0].dataset.rubricRepoBtn) ?? "";
                this.#selectRepo(popover, targetRepo);
            } else {
                const tabs = Array.from(popover.querySelectorAll<HTMLButtonElement>("[data-rubric-tab]"));
                const repo = trigger.dataset.rubricRepo;
                const hasRepoMatch = Boolean(repo && tabs.some((tab) => tab.dataset.rubricTabRepo === repo));
                for (const tab of tabs) {
                    tab.hidden = hasRepoMatch && tab.dataset.rubricTabRepo !== repo;
                }
                const firstTab = tabs.find((tab) => !tab.hidden) ?? tabs[0];
                const targetId = firstTab?.dataset.rubricTab ?? RUBRIC_QUESTION_IDS[0];
                this.#selectQuestion(popover, targetId, false);
                if (tablist) {
                    tablist.scrollLeft = 0;
                    this.#refreshTablistAffordance(popover, tablist);
                }
            }
            if (titleEl) {
                titleEl.textContent = defaultTitle;
            }
        }
        popover.scrollTop = 0;
    }

    #selectQuestion(popover: HTMLElement, questionId: string, moveFocus: boolean): HTMLElement | null {
        const tabs = Array.from(popover.querySelectorAll<HTMLButtonElement>("[data-rubric-tab]"));
        const panels = Array.from(popover.querySelectorAll<HTMLElement>("[data-rubric-panel]"));

        let activeTab: HTMLButtonElement | null = null;
        for (const tab of tabs) {
            const selected = tab.dataset.rubricTab === questionId;
            tab.setAttribute("aria-selected", selected ? "true" : "false");
            tab.tabIndex = selected ? 0 : -1;
            if (selected) activeTab = tab;
        }

        let activePanel: HTMLElement | null = null;
        for (const panel of panels) {
            const match = panel.dataset.rubricPanel === questionId;
            panel.hidden = !match;
            if (match) activePanel = panel;
        }

        if (activeTab && !activeTab.hidden) {
            activeTab.scrollIntoView({
                block: "nearest",
                inline: "nearest",
                container: "nearest",
            } as ScrollIntoViewOptions);
            if (moveFocus) {
                activeTab.focus();
            }
        }

        return activePanel;
    }

    #bindPopoverTabs(popover: HTMLElement, signal: AbortSignal): void {
        const repoBtns = Array.from(popover.querySelectorAll<HTMLButtonElement>("[data-rubric-repo-btn]"));
        for (const btn of repoBtns) {
            btn.addEventListener(
                "click",
                () => {
                    const repo = btn.dataset.rubricRepoBtn;
                    if (!repo) return;
                    this.#selectRepo(popover, repo);
                    const trigger = this.#activeTrigger.get(popover);
                    if (trigger && popover.matches(":popover-open")) {
                        this.#positionPopover(popover, trigger);
                    }
                },
                { signal },
            );
        }

        const tabs = Array.from(popover.querySelectorAll<HTMLButtonElement>("[data-rubric-tab]"));
        if (tabs.length === 0) return;

        const tablist = popover.querySelector<HTMLElement>(".bench-rubric-tablist");
        tablist?.addEventListener(
            "wheel",
            (event) => {
                if (
                    event.ctrlKey ||
                    tablist.scrollWidth <= tablist.clientWidth + 1 ||
                    Math.abs(event.deltaX) >= Math.abs(event.deltaY)
                ) {
                    return;
                }
                let delta = event.deltaY;
                if (event.deltaMode === WheelEvent.DOM_DELTA_LINE) {
                    delta *= 16;
                } else if (event.deltaMode === WheelEvent.DOM_DELTA_PAGE) {
                    delta *= tablist.clientWidth;
                }
                const maxScroll = tablist.scrollWidth - tablist.clientWidth;
                if ((delta > 0 && tablist.scrollLeft < maxScroll - 1) || (delta < 0 && tablist.scrollLeft > 1)) {
                    event.preventDefault();
                    tablist.scrollLeft += delta;
                }
            },
            { passive: false, signal },
        );

        const activateTab = (nextTab: HTMLButtonElement, moveFocus: boolean) => {
            const targetId = nextTab.dataset.rubricTab;
            if (!targetId) return;

            this.#selectQuestion(popover, targetId, moveFocus);
            popover.scrollTop = 0;

            const trigger = this.#activeTrigger.get(popover);
            if (trigger && popover.matches(":popover-open")) {
                this.#positionPopover(popover, trigger);
            }
        };

        for (const tab of tabs) {
            tab.addEventListener(
                "click",
                () => {
                    activateTab(tab, false);
                },
                { signal },
            );
            tab.addEventListener(
                "keydown",
                (event) => {
                    const visibleTabs = tabs.filter((t) => !t.hidden);
                    const curIdx = visibleTabs.indexOf(tab);
                    if (curIdx === -1 || visibleTabs.length === 0) return;

                    let nextIdx: number | null = null;
                    if (event.key === "ArrowRight") {
                        nextIdx = (curIdx + 1) % visibleTabs.length;
                    } else if (event.key === "ArrowLeft") {
                        nextIdx = (curIdx - 1 + visibleTabs.length) % visibleTabs.length;
                    } else if (event.key === "Home") {
                        nextIdx = 0;
                    } else if (event.key === "End") {
                        nextIdx = visibleTabs.length - 1;
                    }
                    if (nextIdx === null) return;
                    event.preventDefault();
                    activateTab(visibleTabs[nextIdx], true);
                },
                { signal },
            );
        }
    }

    #enhanceContentTerms(container: Element): void {
        const codes = Array.from(container.querySelectorAll<HTMLElement>("code"));
        for (const codeEl of codes) {
            if (codeEl.closest("pre, .expressive-code, .not-content, button, a")) continue;
            const term = matchTerm(codeEl.textContent);
            if (!term) continue;
            const questionId = findEnclosingQuestionSlug(codeEl);
            const repo = questionId ? null : findPrecedingRepo(container, codeEl);
            codeEl.replaceWith(
                createTriggerButton(term, (codeEl.textContent ?? "").trim(), "inline", questionId, repo),
            );
        }

        const headers = Array.from(container.querySelectorAll<HTMLTableCellElement>("thead th"));
        for (const th of headers) {
            if (th.closest(".not-content") || th.querySelector("[data-rubric-trigger]")) continue;
            const term = matchTerm(th.textContent);
            if (!term) continue;
            const label = (th.textContent ?? "").trim();
            const questionId = findPrecedingQuestionSlug(container, th);
            const repo = questionId ? null : findPrecedingRepo(container, th);
            th.replaceChildren(createTriggerButton(term, label, "th", questionId, repo));
        }
    }

    #setActiveTrigger(popover: HTMLElement, trigger: HTMLButtonElement): void {
        const prev = this.#activeTrigger.get(popover);
        if (prev && prev !== trigger) {
            prev.setAttribute("aria-expanded", "false");
        }
        trigger.setAttribute("aria-expanded", "true");
        this.#activeTrigger.set(popover, trigger);
    }

    #positionPopover(popover: HTMLElement, trigger: HTMLButtonElement): void {
        const pad = 12;
        const gap = 8;
        const vw = window.innerWidth;
        const vh = window.innerHeight;
        const tRect = trigger.getBoundingClientRect();
        const pRect = popover.getBoundingClientRect();

        const maxLeft = Math.max(pad, vw - pRect.width - pad);
        const left = Math.min(Math.max(tRect.left, pad), maxLeft);

        const belowTop = tRect.bottom + gap;
        const aboveTop = tRect.top - gap - pRect.height;
        let top = belowTop;
        if (belowTop + pRect.height > vh - pad && aboveTop >= pad) {
            top = aboveTop;
        } else {
            top = Math.min(Math.max(belowTop, pad), Math.max(pad, vh - pRect.height - pad));
        }

        popover.style.left = `${Math.round(left)}px`;
        popover.style.top = `${Math.round(top)}px`;
    }
}

export function mountBenchmarkRubric(): void {
    if (!customElements.get("codemap-bench-rubric")) {
        customElements.define("codemap-bench-rubric", CodemapBenchRubric);
    }
}
