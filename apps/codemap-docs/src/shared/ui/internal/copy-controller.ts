export interface CopyFeedbackMessages {
    copied: string;
    failed: string;
}

export function bindCopyButtons(root: HTMLElement, targetSelector: string, messages: CopyFeedbackMessages): void {
    const buttons = Array.from(root.querySelectorAll<HTMLButtonElement>(".cm-copy-btn"));
    const targetEl = root.querySelector<HTMLElement>(targetSelector);
    if (buttons.length === 0 || !targetEl) return;

    const timers = new WeakMap<HTMLElement, number>();

    const report = (button: HTMLButtonElement, ok: boolean) => {
        const tip = button.nextElementSibling as HTMLElement | null;
        if (!tip) return;

        window.clearTimeout(timers.get(button));
        button.toggleAttribute("data-copied", ok);
        button.toggleAttribute("data-failed", !ok);

        const message = ok ? messages.copied : messages.failed;
        // Alternate a trailing NBSP so VoiceOver re-announces repeated feedback.
        tip.textContent = tip.textContent === message ? `${message}\u00A0` : message;

        timers.set(
            button,
            window.setTimeout(() => {
                button.removeAttribute("data-copied");
                button.removeAttribute("data-failed");
                tip.textContent = "";
            }, 2000),
        );
    };

    const executeCopy = async (button: HTMLButtonElement) => {
        const text = (targetEl.dataset.copyValue ?? targetEl.textContent ?? "").trim();
        if (!text) return;
        let ok = true;
        try {
            await navigator.clipboard.writeText(text);
        } catch {
            ok = false;
        }
        report(button, ok);
    };

    if ("CommandEvent" in window) {
        targetEl.addEventListener("command", (event) => {
            const cmdEvent = event as Event & { command?: string; source?: Element | null };
            if (cmdEvent.command === "--copy" && cmdEvent.source instanceof HTMLButtonElement) {
                void executeCopy(cmdEvent.source);
            }
        });
    } else {
        for (const btn of buttons) {
            btn.addEventListener("click", () => {
                void executeCopy(btn);
            });
        }
    }
}
