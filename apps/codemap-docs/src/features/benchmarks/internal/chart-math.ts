export function computePlotY(val: number, minV: number, maxV: number, padTop: number, plotH: number): number {
    return padTop + plotH - ((val - minV) / (maxV - minV)) * plotH;
}

export function buildLinePath(
    values: Array<number | null>,
    xCoords: number[],
    minV: number,
    maxV: number,
    padTop: number,
    plotH: number,
): string {
    const segments: string[] = [];
    let run: string[] = [];

    const flush = () => {
        if (run.length >= 2) {
            segments.push(`M ${run[0]} L ${run.slice(1).join(" L ")}`);
        }
        run = [];
    };

    for (let i = 0; i < values.length; i++) {
        const val = values[i];
        if (val === null || val === undefined) {
            flush();
            continue;
        }
        const x = xCoords[i];
        const y = computePlotY(val, minV, maxV, padTop, plotH);
        run.push(`${x.toFixed(1)},${y.toFixed(1)}`);
    }
    flush();

    return segments.join(" ");
}
