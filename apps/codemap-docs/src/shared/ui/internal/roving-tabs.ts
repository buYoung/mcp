export function bindRovingTablist(
    root: ParentNode,
    tabSelector: string,
    getTabValue: (tab: HTMLButtonElement) => string,
    onSelect: (value: string) => void,
): void {
    const tabs = Array.from(root.querySelectorAll<HTMLButtonElement>(tabSelector));
    if (tabs.length === 0) return;

    const activate = (target: HTMLButtonElement, moveFocus: boolean) => {
        for (const tab of tabs) {
            const selected = tab === target;
            tab.setAttribute("aria-selected", String(selected));
            tab.tabIndex = selected ? 0 : -1;
        }
        if (moveFocus) {
            target.focus();
            target.scrollIntoView({ block: "nearest", inline: "nearest" });
        }
        onSelect(getTabValue(target));
    };

    for (const [idx, tab] of tabs.entries()) {
        tab.addEventListener("click", () => activate(tab, false));
        tab.addEventListener("keydown", (event) => {
            if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;

            let next: number;
            if (event.key === "ArrowRight") next = (idx + 1) % tabs.length;
            else if (event.key === "ArrowLeft") next = (idx - 1 + tabs.length) % tabs.length;
            else if (event.key === "Home") next = 0;
            else if (event.key === "End") next = tabs.length - 1;
            else return;

            event.preventDefault();
            activate(tabs[next], true);
        });
    }
}
