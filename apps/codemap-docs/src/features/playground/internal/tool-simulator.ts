import type { PgLocale, PgState, ToolRender } from "./types";

type MaskKind = "secret" | "shortSecret" | "urlPass" | "sensWebhook" | "glsa" | "email" | "ip" | "rrn" | "card";

function maskValue(s: PgState, kind: MaskKind, raw: string): string {
    if (!s.redactEnabled) return raw;
    if (kind === "secret" || kind === "urlPass") return "[REDACTED]";
    if (kind === "shortSecret") return "*".repeat(raw.length);
    if (kind === "sensWebhook") return s.sensWebhook ? "[REDACTED]" : raw;
    if (kind === "glsa") return s.customRule ? "glsa_[REDACTED]" : raw;
    if (kind === "email") return s.piiEntities.includes("EMAIL_ADDRESS") ? "[REDACTED]" : raw;
    if (kind === "ip") return s.piiEntities.includes("IP_ADDRESS") ? "[REDACTED]" : raw;
    if (kind === "rrn") return s.piiEntities.includes("KR_RRN") ? "[REDACTED]" : raw;
    if (kind === "card") return s.piiEntities.includes("CREDIT_CARD") ? "[REDACTED]" : raw;
    return raw;
}

export function simulateToolOutputs(s: PgState, locale: PgLocale): ToolRender[] {
    const taskPrompt =
        locale === "ko"
            ? "대시보드 저장 시 버전 충돌 오류가 반환되는 경로 확인"
            : "Trace how dashboard save returns a version mismatch error";

    const mailerFields = [
        `42→    webhookSigningKey := "${maskValue(s, "sensWebhook", "whsec_example_value")}"`,
        `43→    serviceRef := "${maskValue(s, "glsa", "glsa_example_service_value")}"`,
        `44→    fromAddr := "${maskValue(s, "email", "alerts@grafana.example.com")}"`,
    ];
    const duplicate = "<--removed duplicated-->";
    const dashboardMismatch = "    if errors.Is(err, dashboards.ErrDashboardVersionMismatch) {";
    const filterSearch = s.jevEnabled && s.jevScope.includes("search");
    const filterRead = s.jevEnabled && s.jevScope.includes("read");
    const filterGrep = s.jevEnabled && s.jevScope.includes("grep");
    const searchParams: ToolRender["params"] = [["query", '"SaveDashboard mailer"']];
    if (s.includeSeen) searchParams.push(["include_seen", "true"]);

    const searchLines: string[] = [];
    if (s.indexMode === "off") {
        searchLines.push(
            'Index unavailable: indexing is off ([index] mode = "off"). Use read/grep/find for live results.',
        );
    } else {
        searchLines.push("# codemap-search");
        searchLines.push("");
        searchLines.push("## 1. pkg/services/dashboards/service/dashboard_service.go");
        searchLines.push("- `method DashboardServiceImpl.SaveDashboard` (L142-153)");

        if (s.contextEnabled) {
            searchLines.push("  - _callers (source/import resolution checked; approximate):_");

            const callers: string[] = [
                "    - `pkg/api/dashboard.go:318` (`HTTPServer.PostDashboard`)",
                "    - `pkg/services/provisioning/dashboards/file_reader.go:204` (`FileReader.saveDashboard`)",
            ];
            if (s.includeTests) {
                callers.push(
                    "    - `pkg/services/dashboards/service/dashboard_service_test.go:88` (`TestSaveDashboard`)",
                );
            }
            searchLines.push(...callers);

            searchLines.push("  - _calls (depth 1, source/import resolution checked):_");
            searchLines.push(
                "    - `buildSaveDashboardCommand` — `pkg/services/dashboards/service/dashboard_service.go:96`",
            );
        }

        if (s.eventsEnabled) {
            searchLines.push("  - _events (static bus routes):_");
            searchLines.push(
                "    - publish `events.DashboardSaved` → subscribe `pkg/services/live/features/dashboard.go:91`",
            );
        }

        searchLines.push("");
        searchLines.push("### results");
        const fullSaveLines = [
            "142→func (dr *DashboardServiceImpl) SaveDashboard(ctx context.Context, dto *dashboards.SaveDashboardDTO) (*dashboards.Dashboard, error) {",
            "143→    cmd, err := dr.buildSaveDashboardCommand(ctx, dto)",
            `144→${dashboardMismatch}`,
            "145→        return nil, err",
            "146→    }",
            "147→    res, err := dr.store.SaveDashboard(ctx, *cmd)",
            "148→    if err != nil {",
            "149→        return nil, err",
            "150→    }",
            "151→    dr.bus.Publish(ctx, &events.DashboardSaved{UID: res.UID})",
            "152→    return res, nil",
            "153→}",
        ];
        searchLines.push(...fullSaveLines);

        if (filterSearch) {
            searchLines.push(
                "- _omitted body: L210-212 (method DeleteDashboard) Jev found no task match in pkg/services/dashboards/service/dashboard_service.go._",
            );
        } else if (s.includeSeen) {
            searchLines.push(
                "210→func (dr *DashboardServiceImpl) DeleteDashboard(ctx context.Context, dashboardId int64, orgId int64) error {",
                "211→    return dr.store.DeleteDashboard(ctx, &dashboards.DeleteDashboardCommand{ID: dashboardId, OrgID: orgId})",
                "212→}",
            );
        }

        searchLines.push("", "## 2. pkg/services/notifications/mailer.go");
        if (filterSearch) {
            searchLines.push(
                "- _omitted body: L38-46 (method SendNotification) Jev found no task match in pkg/services/notifications/mailer.go._",
            );
        } else {
            searchLines.push(
                "- `method Mailer.SendNotification` (L38-46)",
                `39→    authHeader := "Bearer ${maskValue(s, "secret", "eyJhbGciOiJIUzI1NiJ9.grafana.sig")}"`,
                ...mailerFields,
            );
        }
        if (s.docSupport) {
            searchLines.push(
                "",
                "## 3. docs/sources/dashboards/build-dashboards/save-dashboard.md",
                "- `heading Save a dashboard and resolve version conflicts` (L12-34)",
            );
        }
        if (s.exclDirs === "empty") {
            searchLines.push(
                "",
                `## ${s.docSupport ? 4 : 3}. vendor/github.com/grafana/grafana-plugin-sdk-go/backend/dashboard_save.go`,
                "- `func HandleDashboardSave` (L18-41)",
            );
        }
        if (!filterSearch && !s.includeSeen) searchLines.push(duplicate);
    }

    const readParams: ToolRender["params"] = [
        ["file_path", '"pkg/services/notifications/mailer.go"'],
        ["offset", "38"],
        ["limit", "15"],
        ["view", '"source"'],
    ];
    if (s.includeSeen) readParams.push(["include_seen", "true"]);

    const readLines: string[] = [];
    if (s.includeSeen) {
        readLines.push("38→func (m *Mailer) SendNotification(ctx context.Context, payload []byte) error {");
        readLines.push(`39→    authHeader := "Bearer ${maskValue(s, "secret", "eyJhbGciOiJIUzI1NiJ9.grafana.sig")}"`);
    }
    const mailerBody = [
        `40→    adminPassword := "${maskValue(s, "shortSecret", "admin")}"`,
        `41→    dsn := "postgres://grafana:${maskValue(s, "urlPass", "s3cr3tPass!")}@localhost:5432/grafana"`,
        ...mailerFields,
        "45→    return m.dispatch(ctx, dsn, authHeader, adminPassword, webhookSigningKey, serviceRef, fromAddr, payload)",
        "46→}",
    ];
    readLines.push(...mailerBody, `47→var mailHost = "${maskValue(s, "ip", "10.24.8.15")}"`);

    if (filterRead) {
        readLines.push(
            "- _omitted body: L48-52 (function auditMaskSample) Jev found no task match in pkg/services/notifications/mailer.go._",
        );
    } else {
        readLines.push(
            "48→func auditMaskSample() (string, string) {",
            `49→    krRrn := "${maskValue(s, "rrn", "900101-1234567")}"`,
            `50→    testCard := "${maskValue(s, "card", "4532-0151-1283-0366")}"`,
            "51→    return krRrn, testCard",
            "52→}",
        );
    }

    const showCallers = s.outsideCallers && !filterRead;
    if (showCallers && s.indexMode === "off") {
        readLines.push("[Outside callers unavailable: this workspace is not indexed ([index] mode).]");
    } else if (showCallers) {
        readLines.push("[Callers from outside this window (static analysis, approximate)]");
        readLines.push(
            "- SendNotification L38: pkg/services/ngalert/notifier/channels/email.go:164 (EmailNotifier.Notify)",
        );
        if (s.includeTests) {
            readLines.push(
                "- SendNotification L38: pkg/services/notifications/mailer_test.go:72 (TestSendNotification)",
            );
        }
    }
    if (!s.includeSeen) readLines.push(duplicate);

    const pattern = /ErrDashboardVersionMismatch|webhookSigningKey|fromAddr/;
    const grepParams: ToolRender["params"] = [
        ["pattern", `"${pattern.source}"`],
        ["path", '"."'],
        ["view", '"source_grouped"'],
        ["expand", '"none"'],
    ];
    if (s.includeSeen) grepParams.push(["include_seen", "true"]);
    const grepLines: string[] = [
        "# codemap-search",
        "",
        "## 1. pkg/services/dashboards/models.go",
        '48:var ErrDashboardVersionMismatch = errors.New("the dashboard has been changed by someone else")',
        "",
        "## 2. pkg/services/notifications/mailer.go",
    ];
    if (filterGrep) {
        grepLines.push(
            "- _omitted matches: L38-46 (method SendNotification) Jev found no task match in pkg/services/notifications/mailer.go._",
        );
    } else {
        for (const line of mailerBody) {
            if (pattern.test(line)) grepLines.push(line.replace("→", ":"));
        }
    }
    if (s.exclDirs === "empty") {
        grepLines.push("");
        grepLines.push("## 3. vendor/github.com/grafana/sdk/errors.go");
        grepLines.push('19:    ErrDashboardVersionMismatch = "version-mismatch"');
    }
    if (s.includeSeen) {
        grepLines.push(
            "",
            `## ${s.exclDirs === "empty" ? 4 : 3}. pkg/services/dashboards/service/dashboard_service.go`,
            `144:${dashboardMismatch}`,
        );
    } else {
        grepLines.push(duplicate);
    }

    const findParams: ToolRender["params"] = [
        ["pattern", '"*dashboard*service*"'],
        ["path", '"."'],
    ];
    const findLines: string[] = [
        "pkg/services/dashboards/service/dashboard_service.go",
        "pkg/services/dashboards/service/dashboard_service_test.go",
    ];
    if (s.exclDirs === "empty") {
        findLines.push("public/build/dashboard_service_chunk.b84f1a.js");
        findLines.push("vendor/github.com/grafana/sdk/dashboard_service_mock.go");
    }

    const files = 19757 + (s.docSupport ? 1840 : 0) + (s.exclDirs === "empty" ? 4120 : 0);
    const symbols = 312480 + (s.docSupport ? 14200 : 0) + (s.exclDirs === "empty" ? 58900 : 0);
    const initParams: ToolRender["params"] = [];
    const initLines = [
        "Within an MCP connection, search/read/grep omit unchanged source already delivered or repeated in the same response.",
    ];
    if (s.synonymsEnabled) {
        initLines.push(
            "For behavior/flow discovery, first read synonyms' full description and schema, not a clipped tool preview.",
        );
    }
    if (s.jevEnabled && s.jevScope.length) {
        initParams.push(["task", `"${taskPrompt}"`]);
        initLines.push(`Jev filtering is enabled for ${[...s.jevScope].reverse().join(", ")}.`);
    }
    if (s.indexMode !== "off") {
        initLines.push(
            "",
            "# Root Codemap Overview",
            "",
            `- **Total Files**: ${files}`,
            `- **Total Symbols**: ${symbols}`,
            "",
            "## Workspace Scopes",
            "- pkg (11420 files, 201400 symbols) — languages: Go 11420",
            "- public (6530 files, 89370 symbols) — languages: TypeScript 6530",
            "- packages/grafana-ui (1510 files, 19100 symbols) — languages: TypeScript 1510",
        );
        if (s.docSupport) initLines.push("- docs (1840 files, 14200 symbols) — languages: Markdown 1840");
        if (s.exclDirs === "empty") initLines.push("- vendor (3640 files, 56000 symbols) — languages: Go 3640");
    }

    const analyzeParams: ToolRender["params"] = [
        ["target", '"index"'],
        ["sort", '"stored"'],
        ["limit", "2"],
    ];
    let analyzeLines: string[];
    if (s.indexMode === "off") {
        analyzeLines = JSON.stringify(
            { target: "index", status: "index_missing", index_state: "not indexed", summary: {} },
            null,
            2,
        ).split("\n");
    } else {
        const storedBytes = 143130624 + (s.docSupport ? 6200000 : 0) + (s.exclDirs === "empty" ? 31500000 : 0);
        const rows = [
            [76275, 2140, 115, 64, 512, 98210, "unchanged", "pkg/services/sqlstore/migrations/migrations.go"],
            s.docSupport
                ? [81223, 1960, 84, 0, 0, 91400, "unchanged", "docs/sources/administration/configuration/index.md"]
                : [43250, 1180, 72, 31, 1024, 61400, "unchanged", "pkg/api/api.go"],
        ];
        analyzeLines = JSON.stringify(
            {
                target: "index",
                status: "ok",
                index_state: "ready",
                summary: { files, symbols, stored_json_bytes: storedBytes },
                files: {
                    columns: [
                        "size_bytes",
                        "lines",
                        "symbols",
                        "literals",
                        "max_literal_bytes",
                        "stored_json_bytes",
                        "state",
                        "path",
                    ],
                    rows,
                },
            },
            null,
            2,
        ).split("\n");
    }

    const synParams: ToolRender["params"] = s.synonymsEnabled ? [["terms", '["dashboard", "quota"]']] : [];
    const hasEvidence = s.indexMode !== "off";
    const readiness = hasEvidence
        ? "Dictionary ready; codebase evidence ready."
        : "Dictionary ready. Evidence preparing; unfiltered.";
    const synLines = s.synonymsEnabled
        ? [
              '## "dashboard"',
              readiness,
              `Direct (showing 3 of 3${hasEvidence ? "; 3 in code" : ""}): "board", "panel", "scene"`,
              "",
              '## "quota"',
              readiness,
              `Direct (showing 4 of 4${hasEvidence ? "; 4 in code" : ""}): "allowance", "limit", "rate_limit", "threshold"`,
          ]
        : [`${locale === "ko" ? "도구 목록에 없음" : "Not listed"} ([related_terms].enabled = false)`];

    return [
        { id: "search", params: searchParams, lines: searchLines },
        { id: "read", params: readParams, lines: readLines },
        { id: "grep", params: grepParams, lines: grepLines },
        { id: "find", params: findParams, lines: findLines },
        { id: "initial_instructions", params: initParams, lines: initLines },
        { id: "analyze", params: analyzeParams, lines: analyzeLines },
        { id: "synonyms", params: synParams, lines: synLines },
    ];
}
