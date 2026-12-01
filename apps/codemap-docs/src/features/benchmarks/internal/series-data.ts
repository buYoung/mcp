export { buildLinePath, computePlotY } from "./chart-math";

import type { BenchmarkPayload, BenchmarkRepo, BenchmarkSeries, BenchmarkVersion } from "./types";

function computeXCoords(count: number, padLeft: number, plotW: number, inset: number): number[] {
    if (count <= 1) return [padLeft + plotW / 2];
    const span = plotW - inset * 2;
    return Array.from({ length: count }, (_, idx) => padLeft + inset + (span * idx) / (count - 1));
}

function getV100Series(isKo: boolean): BenchmarkSeries[] {
    return [
        {
            id: "codemap-search",
            label: "codemap-search",
            color: "var(--sl-color-text-accent)",
            dash: "",
            width: 2.75,
            primary: true,
            acc: [88.9, 89.8, 90.7],
            accDetail: ["88.9% (96/108)", "89.8% (97/108)", "90.7% (98/108)"],
            tok: [946, 829, 1333],
            tokDetail: isKo
                ? ["946k (비캐시 98k)", "829k (비캐시 101k)", "1,333k (비캐시 133k)"]
                : ["946k (uncached 98k)", "829k (uncached 101k)", "1,333k (uncached 133k)"],
        },
        {
            id: "graphify",
            label: "Graphify",
            color: "#0ea5e9",
            dash: "",
            width: 2,
            primary: false,
            acc: [86.1, 81.5, 87.0],
            accDetail: ["86.1% (93/108)", "81.5% (88/108)", "87.0% (94/108)"],
            tok: [1008, 746, 1183],
            tokDetail: isKo
                ? ["1,008k (비캐시 93k)", "746k (비캐시 93k)", "1,183k (비캐시 108k)"]
                : ["1,008k (uncached 93k)", "746k (uncached 93k)", "1,183k (uncached 108k)"],
        },
        {
            id: "zvec-grep",
            label: "zvec-grep",
            color: "#f59e0b",
            dash: "6 3",
            width: 2,
            primary: false,
            acc: [82.4, 84.5, 80.6],
            accDetail: ["82.4% (89/108)", "84.5%* (71/84)", "80.6% (87/108)"],
            tok: [784, 608, 869],
            tokDetail: isKo
                ? ["784k (비캐시 77k)", "608k* (비캐시 79k)", "869k (비캐시 96k)"]
                : ["784k (uncached 77k)", "608k* (uncached 79k)", "869k (uncached 96k)"],
        },
        {
            id: "rg",
            label: isKo ? "rg (기준군)" : "rg (baseline)",
            color: "#10b981",
            dash: "3 3",
            width: 2,
            primary: false,
            acc: [79.6, 80.6, 82.4],
            accDetail: ["79.6% (86/108)", "80.6% (87/108)", "82.4% (89/108)"],
            tok: [555, 505, 866],
            tokDetail: isKo
                ? ["555k (비캐시 68k)", "505k (비캐시 76k)", "866k (비캐시 104k)"]
                : ["555k (uncached 68k)", "505k (uncached 76k)", "866k (uncached 104k)"],
        },
        {
            id: "codebase-memory",
            label: "codebase-memory",
            color: "#8b5cf6",
            dash: "",
            width: 2,
            primary: false,
            acc: [80.6, 77.8, 78.7],
            accDetail: ["80.6% (87/108)", "77.8% (84/108)", "78.7% (85/108)"],
            tok: [1331, 1190, 1827],
            tokDetail: isKo
                ? ["1,331k (비캐시 89k)", "1,190k (비캐시 113k)", "1,827k (비캐시 144k)"]
                : ["1,331k (uncached 89k)", "1,190k (uncached 113k)", "1,827k (uncached 144k)"],
        },
        {
            id: "codegraph",
            label: "CodeGraph",
            color: "#ef4444",
            dash: "8 3",
            width: 2,
            primary: false,
            acc: [72.2, 78.7, 79.6],
            accDetail: ["72.2% (78/108)", "78.7% (85/108)", "79.6% (86/108)"],
            tok: [1727, 1724, 3309],
            tokDetail: isKo
                ? ["1,727k (비캐시 132k)", "1,724k (비캐시 142k)", "3,309k (비캐시 194k)"]
                : ["1,727k (uncached 132k)", "1,724k (uncached 142k)", "3,309k (uncached 194k)"],
        },
    ];
}

const V120_GRAFANA_EN: BenchmarkSeries[] = [
    {
        id: "codemap-search-1-2-0",
        label: "codemap-search 1.2.0",
        color: "var(--sl-color-text-accent)",
        dash: "",
        width: 2.75,
        primary: true,
        marker: "solid",
        acc: [90.7, 92.6, 88.9, 70.4, 79.6, 64.8],
        accDetail: [
            "90.7% (98/108)",
            "92.6% (100/108)",
            "88.9% (96/108)",
            "70.4% (76/108)",
            "79.6% (86/108)",
            "64.8% (70/108)",
        ],
        tok: [1576, 1516, 1795, 744, 745, 754],
        tokDetail: [
            "1,576k (uncached 141k)",
            "1,516k (uncached 122k)",
            "1,795k (uncached 160k)",
            "744k (uncached 81k)",
            "745k (uncached 91k)",
            "754k (uncached 77k)",
        ],
    },
    {
        id: "codemap-search-1-0-0",
        label: "codemap-search 1.0.0",
        color: "var(--cm-code-fg)",
        dash: "4 3",
        width: 2,
        primary: false,
        marker: "hollow",
        acc: [88.9, 89.8, 90.7, null, null, null],
        accDetail: [
            "88.9% (96/108) · gpt-6.1-sol",
            "89.8% (97/108) · gpt-6.1-sol",
            "90.7% (98/108) · gpt-6.1-sol",
            null,
            null,
            null,
        ],
        tok: [946, 829, 1333, null, null, null],
        tokDetail: [
            "946k (uncached 98k) · gpt-6.1-sol",
            "829k (uncached 101k) · gpt-6.1-sol",
            "1,333k (uncached 133k) · gpt-6.1-sol",
            null,
            null,
            null,
        ],
    },
    {
        id: "graphify",
        label: "Graphify",
        color: "#0ea5e9",
        dash: "",
        width: 2,
        primary: false,
        acc: [77.8, 85.2, 85.2, 64.8, 65.7, 38.0],
        accDetail: [
            "77.8% (84/108)",
            "85.2% (92/108)",
            "85.2% (92/108)",
            "64.8% (70/108)",
            "65.7% (71/108)",
            "38.0% (41/108)",
        ],
        tok: [1270, 1711, 2138, 914, 691, 600],
        tokDetail: [
            "1,270k (uncached 113k)",
            "1,711k (uncached 111k)",
            "2,138k (uncached 129k)",
            "914k (uncached 81k)",
            "691k (uncached 88k)",
            "600k (uncached 66k)",
        ],
    },
    {
        id: "zvec-grep",
        label: "zvec-grep",
        color: "#f59e0b",
        dash: "6 3",
        width: 2,
        primary: false,
        acc: [80.6, 85.4, 85.4, 58.3, 59.3, 63.0],
        accDetail: [
            "80.6%* (58/72)",
            "85.4%* (82/96)",
            "85.4%* (82/96)",
            "58.3% (63/108)",
            "59.3% (64/108)",
            "63.0% (68/108)",
        ],
        tok: [1171, 1207, 1262, 780, 552, 762],
        tokDetail: [
            "1,171k* (uncached 100k)",
            "1,207k* (uncached 98k)",
            "1,262k* (uncached 124k)",
            "780k (uncached 81k)",
            "552k (uncached 78k)",
            "762k (uncached 75k)",
        ],
    },
    {
        id: "rg",
        label: "rg (baseline)",
        color: "#10b981",
        dash: "3 3",
        width: 2,
        primary: false,
        acc: [83.3, 81.5, 86.1, 61.1, 63.0, 68.5],
        accDetail: [
            "83.3% (90/108)",
            "81.5% (88/108)",
            "86.1% (93/108)",
            "61.1% (66/108)",
            "63.0% (68/108)",
            "68.5% (74/108)",
        ],
        tok: [1371, 1304, 1186, 871, 702, 691],
        tokDetail: [
            "1,371k (uncached 110k)",
            "1,304k (uncached 100k)",
            "1,186k (uncached 121k)",
            "871k (uncached 79k)",
            "702k (uncached 94k)",
            "691k (uncached 74k)",
        ],
    },
    {
        id: "codebase-memory",
        label: "codebase-memory",
        color: "#8b5cf6",
        dash: "",
        width: 2,
        primary: false,
        acc: [81.5, 78.7, 80.6, 75.0, 63.0, 65.6],
        accDetail: [
            "81.5% (88/108)",
            "78.7% (85/108)",
            "80.6% (87/108)",
            "75.0% (81/108)",
            "63.0% (68/108)",
            "65.6%* (63/96)",
        ],
        tok: [1540, 1904, 2269, 1053, 709, 1240],
        tokDetail: [
            "1,540k (uncached 123k)",
            "1,904k (uncached 120k)",
            "2,269k (uncached 136k)",
            "1,053k (uncached 83k)",
            "709k (uncached 82k)",
            "1,240k* (uncached 84k)",
        ],
    },
    {
        id: "codegraph",
        label: "CodeGraph",
        color: "#ef4444",
        dash: "8 3",
        width: 2,
        primary: false,
        acc: [87.0, 83.3, 84.3, 64.8, 59.3, 67.6],
        accDetail: [
            "87.0% (94/108)",
            "83.3% (90/108)",
            "84.3% (91/108)",
            "64.8% (70/108)",
            "59.3% (64/108)",
            "67.6% (73/108)",
        ],
        tok: [1939, 2177, 2095, 1028, 691, 948],
        tokDetail: [
            "1,939k (uncached 212k)",
            "2,177k (uncached 111k)",
            "2,095k (uncached 129k)",
            "1,028k (uncached 87k)",
            "691k (uncached 87k)",
            "948k (uncached 94k)",
        ],
    },
];

const V120_GRAFANA_KO: BenchmarkSeries[] = [
    {
        id: "codemap-search-1-2-0",
        label: "codemap-search 1.2.0",
        color: "var(--sl-color-text-accent)",
        dash: "",
        width: 2.75,
        primary: true,
        marker: "solid",
        acc: [90.7, 92.6, 88.9, 70.4, 79.6, 64.8],
        accDetail: [
            "90.7% (98/108)",
            "92.6% (100/108)",
            "88.9% (96/108)",
            "70.4% (76/108)",
            "79.6% (86/108)",
            "64.8% (70/108)",
        ],
        tok: [1576, 1516, 1795, 744, 745, 754],
        tokDetail: [
            "1,576k (비캐시 141k)",
            "1,516k (비캐시 122k)",
            "1,795k (비캐시 160k)",
            "744k (비캐시 81k)",
            "745k (비캐시 91k)",
            "754k (비캐시 77k)",
        ],
    },
    {
        id: "codemap-search-1-0-0",
        label: "codemap-search 1.0.0",
        color: "var(--cm-code-fg)",
        dash: "4 3",
        width: 2,
        primary: false,
        marker: "hollow",
        acc: [88.9, 89.8, 90.7, null, null, null],
        accDetail: [
            "88.9% (96/108) · gpt-6.1-sol",
            "89.8% (97/108) · gpt-6.1-sol",
            "90.7% (98/108) · gpt-6.1-sol",
            null,
            null,
            null,
        ],
        tok: [946, 829, 1333, null, null, null],
        tokDetail: [
            "946k (비캐시 98k) · gpt-6.1-sol",
            "829k (비캐시 101k) · gpt-6.1-sol",
            "1,333k (비캐시 133k) · gpt-6.1-sol",
            null,
            null,
            null,
        ],
    },
    {
        id: "graphify",
        label: "Graphify",
        color: "#0ea5e9",
        dash: "",
        width: 2,
        primary: false,
        acc: [77.8, 85.2, 85.2, 64.8, 65.7, 38.0],
        accDetail: [
            "77.8% (84/108)",
            "85.2% (92/108)",
            "85.2% (92/108)",
            "64.8% (70/108)",
            "65.7% (71/108)",
            "38.0% (41/108)",
        ],
        tok: [1270, 1711, 2138, 914, 691, 600],
        tokDetail: [
            "1,270k (비캐시 113k)",
            "1,711k (비캐시 111k)",
            "2,138k (비캐시 129k)",
            "914k (비캐시 81k)",
            "691k (비캐시 88k)",
            "600k (비캐시 66k)",
        ],
    },
    {
        id: "zvec-grep",
        label: "zvec-grep",
        color: "#f59e0b",
        dash: "6 3",
        width: 2,
        primary: false,
        acc: [80.6, 85.4, 85.4, 58.3, 59.3, 63.0],
        accDetail: [
            "80.6%* (58/72)",
            "85.4%* (82/96)",
            "85.4%* (82/96)",
            "58.3% (63/108)",
            "59.3% (64/108)",
            "63.0% (68/108)",
        ],
        tok: [1171, 1207, 1262, 780, 552, 762],
        tokDetail: [
            "1,171k* (비캐시 100k)",
            "1,207k* (비캐시 98k)",
            "1,262k* (비캐시 124k)",
            "780k (비캐시 81k)",
            "552k (비캐시 78k)",
            "762k (비캐시 75k)",
        ],
    },
    {
        id: "rg",
        label: "rg (기준군)",
        color: "#10b981",
        dash: "3 3",
        width: 2,
        primary: false,
        acc: [83.3, 81.5, 86.1, 61.1, 63.0, 68.5],
        accDetail: [
            "83.3% (90/108)",
            "81.5% (88/108)",
            "86.1% (93/108)",
            "61.1% (66/108)",
            "63.0% (68/108)",
            "68.5% (74/108)",
        ],
        tok: [1371, 1304, 1186, 871, 702, 691],
        tokDetail: [
            "1,371k (비캐시 110k)",
            "1,304k (비캐시 100k)",
            "1,186k (비캐시 121k)",
            "871k (비캐시 79k)",
            "702k (비캐시 94k)",
            "691k (비캐시 74k)",
        ],
    },
    {
        id: "codebase-memory",
        label: "codebase-memory",
        color: "#8b5cf6",
        dash: "",
        width: 2,
        primary: false,
        acc: [81.5, 78.7, 80.6, 75.0, 63.0, 65.6],
        accDetail: [
            "81.5% (88/108)",
            "78.7% (85/108)",
            "80.6% (87/108)",
            "75.0% (81/108)",
            "63.0% (68/108)",
            "65.6%* (63/96)",
        ],
        tok: [1540, 1904, 2269, 1053, 709, 1240],
        tokDetail: [
            "1,540k (비캐시 123k)",
            "1,904k (비캐시 120k)",
            "2,269k (비캐시 136k)",
            "1,053k (비캐시 83k)",
            "709k (비캐시 82k)",
            "1,240k* (비캐시 84k)",
        ],
    },
    {
        id: "codegraph",
        label: "CodeGraph",
        color: "#ef4444",
        dash: "8 3",
        width: 2,
        primary: false,
        acc: [87.0, 83.3, 84.3, 64.8, 59.3, 67.6],
        accDetail: [
            "87.0% (94/108)",
            "83.3% (90/108)",
            "84.3% (91/108)",
            "64.8% (70/108)",
            "59.3% (64/108)",
            "67.6% (73/108)",
        ],
        tok: [1939, 2177, 2095, 1028, 691, 948],
        tokDetail: [
            "1,939k (비캐시 212k)",
            "2,177k (비캐시 111k)",
            "2,095k (비캐시 129k)",
            "1,028k (비캐시 87k)",
            "691k (비캐시 87k)",
            "948k (비캐시 94k)",
        ],
    },
];

const V120_ZED_EN: BenchmarkSeries[] = [
    {
        id: "codemap-search-1-2-0",
        label: "codemap-search 1.2.0",
        color: "var(--sl-color-text-accent)",
        dash: "",
        width: 2.75,
        primary: true,
        marker: "solid",
        acc: [61.1, 60.2, 63.0, 65.7, 66.7, 57.4],
        accDetail: [
            "61.1% (66/108)",
            "60.2% (65/108)",
            "63.0% (68/108)",
            "65.7% (71/108)",
            "66.7% (72/108)",
            "57.4% (62/108)",
        ],
        tok: [1020, 1387, 1588, 1046, 944, 1082],
        tokDetail: [
            "1,020k (uncached 121k)",
            "1,387k (uncached 112k)",
            "1,588k (uncached 145k)",
            "1,046k (uncached 91k)",
            "944k (uncached 103k)",
            "1,082k (uncached 91k)",
        ],
    },
    {
        id: "graphify",
        label: "Graphify",
        color: "#0ea5e9",
        dash: "",
        width: 2,
        primary: false,
        acc: [58.3, 64.6, 58.3, 54.6, 56.5, 50.9],
        accDetail: [
            "58.3% (63/108)",
            "64.6%* (62/96)",
            "58.3% (63/108)",
            "54.6% (59/108)",
            "56.5% (61/108)",
            "50.9% (55/108)",
        ],
        tok: [1057, 941, 1667, 968, 885, 1170],
        tokDetail: [
            "1,057k (uncached 97k)",
            "941k* (uncached 94k)",
            "1,667k (uncached 123k)",
            "968k (uncached 88k)",
            "885k (uncached 98k)",
            "1,170k (uncached 95k)",
        ],
    },
    {
        id: "zvec-grep",
        label: "zvec-grep",
        color: "#f59e0b",
        dash: "6 3",
        width: 2,
        primary: false,
        acc: [50.0, 61.1, 59.3, 49.1, 53.7, 59.3],
        accDetail: [
            "50.0% (54/108)",
            "61.1% (66/108)",
            "59.3% (64/108)",
            "49.1% (53/108)",
            "53.7% (58/108)",
            "59.3% (64/108)",
        ],
        tok: [771, 885, 1113, 1197, 708, 943],
        tokDetail: [
            "771k (uncached 82k)",
            "885k (uncached 85k)",
            "1,113k (uncached 115k)",
            "1,197k (uncached 97k)",
            "708k (uncached 89k)",
            "943k (uncached 91k)",
        ],
    },
    {
        id: "rg",
        label: "rg (baseline)",
        color: "#10b981",
        dash: "3 3",
        width: 2,
        primary: false,
        acc: [58.3, 62.0, 56.5, 60.2, 58.3, 58.3],
        accDetail: [
            "58.3% (63/108)",
            "62.0% (67/108)",
            "56.5% (61/108)",
            "60.2% (65/108)",
            "58.3% (63/108)",
            "58.3% (63/108)",
        ],
        tok: [724, 892, 1080, 1374, 965, 1664],
        tokDetail: [
            "724k (uncached 85k)",
            "892k (uncached 91k)",
            "1,080k (uncached 115k)",
            "1,374k (uncached 102k)",
            "965k (uncached 103k)",
            "1,664k (uncached 118k)",
        ],
    },
    {
        id: "codebase-memory",
        label: "codebase-memory",
        color: "#8b5cf6",
        dash: "",
        width: 2,
        primary: false,
        acc: [54.6, 56.5, 56.5, 50.9, 56.5, 57.4],
        accDetail: [
            "54.6% (59/108)",
            "56.5% (61/108)",
            "56.5% (61/108)",
            "50.9% (55/108)",
            "56.5% (61/108)",
            "57.4% (62/108)",
        ],
        tok: [887, 1190, 1856, 1408, 1110, 1864],
        tokDetail: [
            "887k (uncached 101k)",
            "1,190k (uncached 109k)",
            "1,856k (uncached 124k)",
            "1,408k (uncached 94k)",
            "1,110k (uncached 100k)",
            "1,864k (uncached 110k)",
        ],
    },
    {
        id: "codegraph",
        label: "CodeGraph",
        color: "#ef4444",
        dash: "8 3",
        width: 2,
        primary: false,
        acc: [59.3, 55.6, 56.5, 50.0, 52.8, 46.3],
        accDetail: [
            "59.3% (64/108)",
            "55.6% (60/108)",
            "56.5% (61/108)",
            "50.0% (54/108)",
            "52.8% (57/108)",
            "46.3% (50/108)",
        ],
        tok: [1234, 2072, 2099, 981, 1103, 1021],
        tokDetail: [
            "1,234k (uncached 186k)",
            "2,072k (uncached 106k)",
            "2,099k (uncached 123k)",
            "981k (uncached 99k)",
            "1,103k (uncached 122k)",
            "1,021k (uncached 107k)",
        ],
    },
];

const V120_ZED_KO: BenchmarkSeries[] = [
    {
        id: "codemap-search-1-2-0",
        label: "codemap-search 1.2.0",
        color: "var(--sl-color-text-accent)",
        dash: "",
        width: 2.75,
        primary: true,
        marker: "solid",
        acc: [61.1, 60.2, 63.0, 65.7, 66.7, 57.4],
        accDetail: [
            "61.1% (66/108)",
            "60.2% (65/108)",
            "63.0% (68/108)",
            "65.7% (71/108)",
            "66.7% (72/108)",
            "57.4% (62/108)",
        ],
        tok: [1020, 1387, 1588, 1046, 944, 1082],
        tokDetail: [
            "1,020k (비캐시 121k)",
            "1,387k (비캐시 112k)",
            "1,588k (비캐시 145k)",
            "1,046k (비캐시 91k)",
            "944k (비캐시 103k)",
            "1,082k (비캐시 91k)",
        ],
    },
    {
        id: "graphify",
        label: "Graphify",
        color: "#0ea5e9",
        dash: "",
        width: 2,
        primary: false,
        acc: [58.3, 64.6, 58.3, 54.6, 56.5, 50.9],
        accDetail: [
            "58.3% (63/108)",
            "64.6%* (62/96)",
            "58.3% (63/108)",
            "54.6% (59/108)",
            "56.5% (61/108)",
            "50.9% (55/108)",
        ],
        tok: [1057, 941, 1667, 968, 885, 1170],
        tokDetail: [
            "1,057k (비캐시 97k)",
            "941k* (비캐시 94k)",
            "1,667k (비캐시 123k)",
            "968k (비캐시 88k)",
            "885k (비캐시 98k)",
            "1,170k (비캐시 95k)",
        ],
    },
    {
        id: "zvec-grep",
        label: "zvec-grep",
        color: "#f59e0b",
        dash: "6 3",
        width: 2,
        primary: false,
        acc: [50.0, 61.1, 59.3, 49.1, 53.7, 59.3],
        accDetail: [
            "50.0% (54/108)",
            "61.1% (66/108)",
            "59.3% (64/108)",
            "49.1% (53/108)",
            "53.7% (58/108)",
            "59.3% (64/108)",
        ],
        tok: [771, 885, 1113, 1197, 708, 943],
        tokDetail: [
            "771k (비캐시 82k)",
            "885k (비캐시 85k)",
            "1,113k (비캐시 115k)",
            "1,197k (비캐시 97k)",
            "708k (비캐시 89k)",
            "943k (비캐시 91k)",
        ],
    },
    {
        id: "rg",
        label: "rg (기준군)",
        color: "#10b981",
        dash: "3 3",
        width: 2,
        primary: false,
        acc: [58.3, 62.0, 56.5, 60.2, 58.3, 58.3],
        accDetail: [
            "58.3% (63/108)",
            "62.0% (67/108)",
            "56.5% (61/108)",
            "60.2% (65/108)",
            "58.3% (63/108)",
            "58.3% (63/108)",
        ],
        tok: [724, 892, 1080, 1374, 965, 1664],
        tokDetail: [
            "724k (비캐시 85k)",
            "892k (비캐시 91k)",
            "1,080k (비캐시 115k)",
            "1,374k (비캐시 102k)",
            "965k (비캐시 103k)",
            "1,664k (비캐시 118k)",
        ],
    },
    {
        id: "codebase-memory",
        label: "codebase-memory",
        color: "#8b5cf6",
        dash: "",
        width: 2,
        primary: false,
        acc: [54.6, 56.5, 56.5, 50.9, 56.5, 57.4],
        accDetail: [
            "54.6% (59/108)",
            "56.5% (61/108)",
            "56.5% (61/108)",
            "50.9% (55/108)",
            "56.5% (61/108)",
            "57.4% (62/108)",
        ],
        tok: [887, 1190, 1856, 1408, 1110, 1864],
        tokDetail: [
            "887k (비캐시 101k)",
            "1,190k (비캐시 109k)",
            "1,856k (비캐시 124k)",
            "1,408k (비캐시 94k)",
            "1,110k (비캐시 100k)",
            "1,864k (비캐시 110k)",
        ],
    },
    {
        id: "codegraph",
        label: "CodeGraph",
        color: "#ef4444",
        dash: "8 3",
        width: 2,
        primary: false,
        acc: [59.3, 55.6, 56.5, 50.0, 52.8, 46.3],
        accDetail: [
            "59.3% (64/108)",
            "55.6% (60/108)",
            "56.5% (61/108)",
            "50.0% (54/108)",
            "52.8% (57/108)",
            "46.3% (50/108)",
        ],
        tok: [1234, 2072, 2099, 981, 1103, 1021],
        tokDetail: [
            "1,234k (비캐시 186k)",
            "2,072k (비캐시 106k)",
            "2,099k (비캐시 123k)",
            "981k (비캐시 99k)",
            "1,103k (비캐시 122k)",
            "1,021k (비캐시 107k)",
        ],
    },
];

export function getBenchmarkChartModel(
    locale: "en" | "ko",
    version: BenchmarkVersion = "v1-2-0",
    repo: BenchmarkRepo = "grafana",
): {
    envs: string[];
    envLines: string[][];
    series: BenchmarkSeries[];
    xCoords: number[];
    svgW: number;
    svgH: number;
    padLeft: number;
    padRight: number;
    padTop: number;
    padBottom: number;
    accMin: number;
    accMax: number;
    accTicks: number[];
    tokMax: number;
    tokTicks: number[];
    titleAcc: string;
    titleTok: string;
    toggleGroupLabel: string;
    payload: BenchmarkPayload;
} {
    const isKo = locale === "ko";
    const titleAcc = isKo ? "정답 충족률 (%)" : "Fulfilled rate (%)";
    const titleTok = isKo ? "답변당 평균 총 토큰 (k)" : "Mean total tokens / answer (k)";
    const toggleGroupLabel = isKo ? "비교 도구 표시 전환" : "Toggle tool series";

    if (version === "v1-0-0") {
        const svgW = 460;
        const svgH = 260;
        const padLeft = 52;
        const padRight = 32;
        const padTop = 16;
        const padBottom = 34;
        const plotW = svgW - padLeft - padRight;
        const plotH = svgH - padTop - padBottom;
        const envs = ["pi direct", "pi codemode", "Codex code mode"];
        const envLines = envs.map((e) => [e]);
        const xCoords = computeXCoords(envs.length, padLeft, plotW, 18);
        const series = getV100Series(isKo);
        return {
            envs,
            envLines,
            series,
            xCoords,
            svgW,
            svgH,
            padLeft,
            padRight,
            padTop,
            padBottom,
            accMin: 70,
            accMax: 95,
            accTicks: [70, 75, 80, 85, 90, 95],
            tokMax: 3500,
            tokTicks: [0, 1000, 2000, 3000, 3500],
            titleAcc,
            titleTok,
            toggleGroupLabel,
            payload: {
                envs,
                series,
                xCoords,
                padTop,
                plotH,
                padLeft,
                padRight,
                svgW,
            },
        };
    }

    const svgW = 500;
    const svgH = 276;
    const padLeft = 52;
    const padRight = 24;
    const padTop = 16;
    const padBottom = 44;
    const plotW = svgW - padLeft - padRight;
    const plotH = svgH - padTop - padBottom;
    const envs = [
        "pi direct (Sol)",
        "pi codemode (Sol)",
        "Codex code mode (Sol)",
        "pi direct (Opus)",
        "pi codemode (Opus)",
        "Claude Code (Opus)",
    ];
    const envLines = [
        ["pi direct", "(Sol)"],
        ["pi codemode", "(Sol)"],
        ["Codex", "(Sol)"],
        ["pi direct", "(Opus)"],
        ["pi codemode", "(Opus)"],
        ["Claude Code", "(Opus)"],
    ];
    const xCoords = computeXCoords(envs.length, padLeft, plotW, 24);
    const series = repo === "zed" ? (isKo ? V120_ZED_KO : V120_ZED_EN) : isKo ? V120_GRAFANA_KO : V120_GRAFANA_EN;
    const accMin = repo === "zed" ? 40 : 35;
    const accMax = repo === "zed" ? 70 : 95;
    const accTicks = repo === "zed" ? [40, 45, 50, 55, 60, 65, 70] : [35, 50, 65, 80, 95];
    const tokMax = 2500;
    const tokTicks = [0, 500, 1000, 1500, 2000, 2500];

    return {
        envs,
        envLines,
        series,
        xCoords,
        svgW,
        svgH,
        padLeft,
        padRight,
        padTop,
        padBottom,
        accMin,
        accMax,
        accTicks,
        tokMax,
        tokTicks,
        titleAcc,
        titleTok,
        toggleGroupLabel,
        payload: {
            envs,
            series,
            xCoords,
            padTop,
            plotH,
            padLeft,
            padRight,
            svgW,
        },
    };
}
