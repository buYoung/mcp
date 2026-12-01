export type BenchmarkVersion = "v1-1-0" | "v0-14-2";

export type BenchmarkRepo = "grafana" | "zed";

export interface BenchmarkSeries {
    id: string;
    label: string;
    color: string;
    dash: string;
    width: number;
    primary: boolean;
    acc: number[];
    accDetail: string[];
    tok: number[];
    tokDetail: string[];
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
