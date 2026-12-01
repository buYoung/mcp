import starlight from "@astrojs/starlight";
import { defineConfig } from "astro/config";

export default defineConfig({
    site: "https://codemap-search.pages.dev",
    integrations: [
        starlight({
            title: "codemap-search",
            customCss: ["./src/styles/tokens.css", "./src/styles/layout-docs.css"],
            components: {
                SocialIcons: "./src/components/SocialIcons.astro",
            },
            defaultLocale: "root",
            locales: {
                root: {
                    label: "English",
                    lang: "en",
                },
                ko: {
                    label: "한국어",
                    lang: "ko",
                },
            },
            social: [
                {
                    icon: "github",
                    label: "GitHub",
                    href: "https://github.com/buYoung/mcp",
                },
            ],
            sidebar: [
                {
                    label: "Getting Started",
                    translations: { ko: "시작하기" },
                    items: [
                        {
                            slug: "getting-started/installation",
                            label: "Installation",
                            translations: { ko: "설치" },
                        },
                        {
                            slug: "getting-started/client-setup",
                            label: "MCP Client Setup",
                            translations: { ko: "MCP 클라이언트 등록" },
                        },
                    ],
                },
                {
                    label: "Usage",
                    translations: { ko: "사용 방법" },
                    items: [
                        {
                            slug: "usage/tools",
                            label: "MCP Tools",
                            translations: { ko: "탐색 도구 사용" },
                        },
                        {
                            slug: "usage/cli-and-analysis",
                            label: "CLI & Analysis",
                            translations: { ko: "CLI 및 색인·읽기 분석" },
                        },
                        {
                            slug: "usage/languages",
                            label: "Supported Languages & Indexing",
                            translations: { ko: "지원 언어 및 색인 규칙" },
                        },
                    ],
                },
                {
                    label: "Configuration",
                    translations: { ko: "설정" },
                    items: [
                        {
                            slug: "configuration",
                            label: "Configuration Reference",
                            translations: { ko: "설정 레퍼런스" },
                        },
                        {
                            slug: "configuration/pii-redaction",
                            label: "PII Redaction",
                            translations: { ko: "PII 마스킹" },
                        },
                    ],
                },
                {
                    label: "Benchmarks",
                    translations: { ko: "벤치마크" },
                    items: [
                        {
                            slug: "benchmarks",
                            label: "Summary",
                            translations: { ko: "요약" },
                        },
                        {
                            slug: "benchmarks/details",
                            label: "Detailed Results",
                            translations: { ko: "상세 결과" },
                        },
                        {
                            label: "Archive",
                            translations: { ko: "이전 버전" },
                            collapsed: true,
                            items: [
                                {
                                    slug: "benchmarks/v0-14-2",
                                    label: "v0.14.2 Summary",
                                    translations: { ko: "v0.14.2 요약" },
                                },
                                {
                                    slug: "benchmarks/v0-14-2/details",
                                    label: "v0.14.2 Details",
                                    translations: { ko: "v0.14.2 상세 결과" },
                                },
                            ],
                        },
                    ],
                },
                {
                    slug: "changelog",
                    label: "Changelog",
                    translations: { ko: "변경 이력" },
                },
            ],
        }),
    ],
});
