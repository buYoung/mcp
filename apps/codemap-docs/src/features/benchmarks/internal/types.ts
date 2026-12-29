export type BenchmarkVersion = "v1-3-0" | "v1-2-0" | "v1-0-0";

export type BenchmarkRepo = "grafana" | "zed";

export interface BenchmarkSeries {
    id: string;
    label: string;
    color: string;
    dash: string;
    width: number;
    primary: boolean;
    marker?: "solid" | "hollow";
    acc: Array<number | null>;
    accDetail: Array<string | null>;
    tok: Array<number | null>;
    tokDetail: Array<string | null>;
}

export interface BenchmarkPayload {
    envs: string[];
    series: BenchmarkSeries[];
    xCoords: number[];
    padTop: number;
    plotH: number;
    padLeft: number;
    padRight: number;
    svgW: number;
}
