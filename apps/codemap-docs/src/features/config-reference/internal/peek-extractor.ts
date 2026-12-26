function cloneWithoutIds(source: Element): Element {
    const clone = source.cloneNode(true) as Element;
    clone.removeAttribute("id");
    for (const el of Array.from(clone.querySelectorAll("[id]"))) {
        el.removeAttribute("id");
    }
    return clone;
}

export function findPeekTarget(container: Element, hash: string): HTMLElement | null {
    if (!hash.startsWith("#") || hash.length < 2) return null;
    let id: string;
    try {
        id = decodeURIComponent(hash.slice(1));
    } catch {
        return null;
    }
    return container.querySelector<HTMLElement>(`#${CSS.escape(id)}`);
}

export function extractPeekContent(container: Element, hash: string): { title: string; frag: DocumentFragment } | null {
    const target = findPeekTarget(container, hash);
    if (!target) return null;

    const frag = document.createDocumentFragment();

    if (target instanceof HTMLDetailsElement) {
        const summary = target.querySelector(":scope > summary");
        const title = (summary?.textContent ?? target.id).trim();
        for (const child of Array.from(target.children)) {
            if (child !== summary) frag.append(cloneWithoutIds(child));
        }
        return { title, frag };
    }

    if (target.hasAttribute("data-peek-block")) {
        const title = target.getAttribute("data-peek-title") ?? target.id;
        frag.append(cloneWithoutIds(target));
        return { title, frag };
    }

    const headingWrapper = target.closest(".sl-heading-wrapper") ?? target;
    const tagMatch = /^H([1-6])$/.exec(target.tagName);
    const baseLevel = tagMatch ? Number(tagMatch[1]) : 3;
    const title = (target.textContent ?? "").trim();

    let cursor = headingWrapper.nextElementSibling;
    while (cursor) {
        const innerHeading = cursor.matches("h1, h2, h3, h4, h5, h6")
            ? cursor
            : cursor.querySelector(":scope > h1, :scope > h2, :scope > h3, :scope > h4, :scope > h5, :scope > h6");
        if (innerHeading) {
            const m = /^H([1-6])$/.exec(innerHeading.tagName);
            const nextLevel = m ? Number(m[1]) : 6;
            if (nextLevel <= baseLevel) break;
        }
        frag.append(cloneWithoutIds(cursor));
        cursor = cursor.nextElementSibling;
    }
    return { title, frag };
}
