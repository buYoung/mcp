import type { RubricEntry, RubricQuestion, RubricRepo, RubricTermId } from "./rubric-types";

export type {
    InlineSegment,
    RubricEntry,
    RubricFactItem,
    RubricLang,
    RubricQuestion,
    RubricQuestionId,
    RubricRepo,
    RubricTermId,
} from "./rubric-types";
export { RUBRIC_QUESTION_IDS } from "./rubric-types";

const KO_CORE_QUESTIONS: RubricQuestion[] = [
    {
        id: "git-sync-job-dispatch",
        repo: "grafana",
        tabLabel: "Git 동기화 작업",
        singleTitle: "git-sync-job-dispatch · Core (7)",
        items: [
            {
                lang: "TS ↔ Go",
                text: "TS 화면 버튼과 Go 리포지토리 컨트롤러·웹훅의 동기화 요청이 버스 메시지가 아니라 Go `JobQueue.Insert`로 모입니다.",
            },
            {
                lang: "Go",
                text: "`JobQueue.Insert`가 메모리 큐 대신 typed client `Create`로 API 서버에 `Job` 리소스를 저장합니다.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "KV 백엔드 쓰기 커밋 후 `publishWatchNotification`이 `us.watch.v1.{group}.{namespace}.{resource}` subject로 NATS 알림을 발행합니다.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "NATS 활성 시 job informer가 같은 규칙의 와일드카드 subject를 `provisioning-informer` 큐 그룹으로 구독합니다(비활성 시 apiserver `SharedInformer`).",
            },
            {
                lang: "Go",
                text: "알림이 최소 `namespace/name` `Job` 객체로 `OnAdd`에 전달되고, 드라이버 `AddFunc`가 해당 키를 workqueue에 넣습니다.",
            },
            {
                lang: "Go",
                text: "워커가 API `Update`로 `claim` 라벨을 써 작업을 선점하고, `IsSupported`로 `pull` 처리기(`SyncWorker`)를 선택합니다.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "버스는 본문 없는 메타데이터 신호만 나르며(작업 내용은 API 리소스로 전달), 알림이 빠지거나 NATS가 꺼져도 주기 `re-list`가 작업을 재투입합니다.",
            },
        ],
    },
    {
        id: "alertmanager-config-autosync",
        repo: "grafana",
        tabLabel: "Alertmanager 동기화",
        singleTitle: "alertmanager-config-autosync · Core (7)",
        items: [
            {
                lang: "TS",
                text: "설정 화면이 k8s 클라이언트로 싱글턴 `Config` `default`를 읽고, 저장·해제 시 `/spec/externalAlertmanagerSync`를 JSON-patch합니다.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "어드미션 검증기가 `Config` 쓰기(`default` 이름)를 검사하고, 주입된 콜백으로 ini 우선 설정 차단과 Mimir/Cortex 데이터소스 여부를 확인합니다.",
            },
            {
                lang: "Go",
                text: "동기화는 `Config` 컨트롤러가 아니라 `MultiOrgAlertmanager` 주기 폴링 선처리의 org별 `FetchExtraConfig`로 실행됩니다.",
            },
            {
                lang: "Go",
                text: "대상 UID는 ini `external_alertmanager_uid`를 우선 사용하고, 없으면 워커가 서비스 신원 k8s 클라이언트로 `Config` `default`를 읽습니다.",
            },
            {
                lang: "Go",
                text: "외부 설정을 데이터소스 프록시 HTTP로 조회한 뒤 `SaveAndApplyExtraConfiguration`으로 Alertmanager 설정 저장소에 저장합니다.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "워커가 동기화 결과를 `Config.status`(`ExternalAlertmanagerSynced` 조건과 `status.externalAlertmanagerSync`)에 기록하고, 없으면 싱글턴을 생성합니다.",
                hasSideEffect: true,
            },
            {
                lang: "TS ↔ Go",
                text: "TS 화면이 Go 워커의 조건 문자열(`ExternalAlertmanagerSynced`, `MergeCommitted`, `NotConfigured`)로 동기화·대기·ini 관리 상태를 해석합니다.",
            },
        ],
    },
    {
        id: "scope-annotation-filter",
        repo: "grafana",
        tabLabel: "스코프 주석",
        singleTitle: "scope-annotation-filter · Core (7)",
        items: [
            {
                lang: "TS",
                text: "`scopeFilters`가 켜지면 `ScopesContext`·`ScopesVariable`이 노출되며, 주석 경로에는 스코프 `metadata.name` 문자열 배열만 전달됩니다.",
            },
            {
                lang: "TS",
                text: "Grafana 데이터소스 `getAnnotations`가 `request.scopes`를 `annotationServer().query`로 넘기고, 패널 컨텍스트는 현재 스코프 이름을 `save`·`update`에 전달합니다.",
            },
            {
                lang: "TS",
                text: "주석 목록 패널이 `ScopesContext`를 구독해 스코프 이름이 바뀔 때마다 `annotationServer()`를 거치지 않고 `annotationK8sClient.search`를 직접 호출합니다.",
            },
            {
                lang: "TS",
                text: "`annotationServer()`는 플래그와 `annotation.grafana.app` discovery가 모두 참일 때만 k8s 클라이언트를 쓰며, 아니면 레거시 `/api/annotations`가 `scopes`를 버립니다.",
                hasSideEffect: true,
            },
            {
                lang: "TS",
                text: "k8s 주석 클라이언트가 `/apis/annotation.grafana.app/v0alpha1/.../search`에 반복 `scope` 쿼리 키를 보내고, 생성·수정 요청 본문에 `spec.scopes`를 담아 전송합니다.",
            },
            {
                lang: "Go",
                text: "`[annotations.app_platform] enabled`가 참일 때만 annotation 앱이 설치되며, 커스텀 `search` 핸들러가 `scope`를 `ListOptions.Scopes`로 파싱해 `store.List`를 호출합니다.",
            },
            {
                lang: "Go",
                text: "`store_backend`로 저장소를 선택하며, `memory`·`postgres`·`gRPC`는 스코프를 저장·필터하지만 기본 `legacy-sql` 어댑터는 저장·조회 모두에서 스코프를 누락합니다.",
                hasSideEffect: true,
            },
        ],
    },
    {
        id: "agent-sandbox-isolation",
        repo: "zed",
        tabLabel: "에이전트 샌드박스",
        singleTitle: "agent-sandbox-isolation · Core (7)",
        items: [
            {
                lang: "Rust",
                text: "`SandboxingFeatureFlag`, 로컬 프로젝트 여부, OS 지원, `!allow_unsandboxed` 조건에 따라 모델에 노출할 터미널 도구 변형(`SandboxedTerminalTool` vs 일반 `TerminalTool`)을 고릅니다.",
            },
            {
                lang: "Rust",
                text: "기본 쓰기 허용 경로는 `cwd`가 아니라 프로젝트 워크트리 루트들에서 계산하며, 워크트리 `.git`과 저장소 git·common 디렉터리는 보호 경로로 쓰기를 막습니다.",
            },
            {
                lang: "Rust",
                text: "기본 범위를 넘는 `SandboxRequest`는 `ThreadSandboxGrants`와 영구 `SandboxPermissions` 합집합(`covers_with_persistent`)으로 검사해 미충족 시 승인을 묻고, 스레드 승인은 `DbSandboxGrants`로 DB에 저장합니다.",
                hasSideEffect: true,
            },
            {
                lang: "Rust",
                text: "`SandboxWrap::to_policy`가 정책을 만든 뒤 `Sandbox::new`/`wrap`이 OS별 백엔드(macOS Seatbelt, Linux Bubblewrap, Windows WSL Bubblewrap)로 명령을 래핑합니다.",
            },
            {
                lang: "Rust",
                text: "제한 네트워크 정책은 명령별 인프로세스 `http_proxy`를 띄워 프록시 환경변수를 주입하며, 정책 거부 시에만 `511`을 반환하고 일반 네트워크 오류는 응답 없이 닫습니다.",
                hasSideEffect: true,
            },
            {
                lang: "Rust",
                text: "`PinnedHost`·`is_forbidden_ip`가 루프백·사설·링크로컬 IP와 DNS 리바인딩을 차단해 검증된 주소에 연결을 고정하며, `FetchTool`도 같은 호스트 승인과 금지 IP 검사를 리다이렉트 홉마다 재적용합니다.",
            },
            {
                lang: "Rust",
                text: "샌드박스 생성·프로브 실패 시 조용히 비격리로 실행하지 않고 폴백 승인 프롬프트(또는 fail-closed 중단)를 거쳐 스레드 폴백을 `sandbox_fallback`에 별도 기록합니다.",
                hasSideEffect: true,
            },
        ],
    },
    {
        id: "branch-diff-and-gutter-base",
        repo: "zed",
        tabLabel: "브랜치 Diff·여백",
        singleTitle: "branch-diff-and-gutter-base · Core (7)",
        items: [
            {
                lang: "Rust",
                text: "`GitPanel`이 `ChangesMode::Uncommitted`와 `ChangesMode::Branch` 사이를 전환하며, `DiffBufferList`는 브랜치 모드일 때만 지연 생성·동기화합니다.",
            },
            {
                lang: "Rust",
                text: "`BranchBase`는 `picked` 기준을 우선 쓰고 없으면 저장소 기본 브랜치를 지연 조회하며, 활성 `BranchDiff` 탭의 기준 변경은 `FollowedBranchDiff` 구독으로 패널에 반영합니다.",
            },
            {
                lang: "Rust",
                text: "`DiffBufferList`가 `GitStoreEvent`(`StatusesChanged`·`HeadChanged`·`BranchListChanged`)를 구독하고, `Merge` 모드에서는 트리 diff 재로딩 완료 뒤 `FileListChanged`를 발행합니다.",
            },
            {
                lang: "Rust",
                text: "`reload_tree_diff`가 `DiffTreeType::MergeBase`(`base..HEAD`)와 `MergeBaseWithWorktree`를 `try_join!`으로 병렬 조회하고, `Repository::diff_tree`가 `git merge-base` 기반 트리 비교를 수행합니다.",
            },
            {
                lang: "Rust",
                text: "작업 트리 상태(`status_overrides_tree`)와 `tree_diff`를 합쳐 파일별 `BufferDiff`(`open_diff_since`/빈 기준/미커밋 폴백)를 열고, `DiffMultibuffer`가 hunk·충돌 발췌를 `MultiBuffer`·`SplittableEditor`에 등록합니다.",
            },
            {
                lang: "Rust",
                text: "`BranchDiff::new_with_base_ref`가 전용 `HiddenDiffHunkRenderer` 등으로 `DiffMultibuffer`를 구성하고, 툴바 기준 변경 시 공유 `display_diff`는 별도 탭 배포로 보호하고 비공유 탭은 `set_merge_base`로 제자리 갱신합니다.",
            },
            {
                lang: "Rust",
                text: "전역 `GitDiffBaseSetting`(`Head`/`DefaultBranch`)이 `GitStore::set_diff_base`·`ensure_display_diff`로 이어지고, `Editor::update_uncommitted_diff_for_buffer`가 `open_display_diff`→`open_diff_since`(또는 미커밋 폴백)로 여백 diff를 적용합니다.",
            },
        ],
    },
    {
        id: "lsp-call-hierarchy",
        repo: "zed",
        tabLabel: "LSP 호출 계층",
        singleTitle: "lsp-call-hierarchy · Core (7)",
        items: [
            {
                lang: "Rust",
                text: "LSP 클라이언트가 `CallHierarchyClientCapabilities`를 광고하고 `dynamic_registration`이 `textDocument/prepareCallHierarchy` 동적 등록·해제를 반영합니다.",
            },
            {
                lang: "Rust",
                text: "`ShowIncomingCalls`·`ShowOutgoingCalls` 액션이 `CallHierarchyView` 모달을 열고 진입 전 편집기 스크롤 위치(`prev_scroll_position`)를 저장합니다.",
            },
            {
                lang: "Rust",
                text: "`fetch_root`가 `Project`·`LspStore::prepare_call_hierarchy`로 지원 언어 서버들에 팬아웃해 `CallHierarchyItem`으로 변환한 뒤 `dedup_call_hierarchy_items`로 중복을 제거합니다.",
            },
            {
                lang: "Rust",
                text: "후속 `incoming_calls`·`outgoing_calls`는 팬아웃하지 않고 항목의 원본 `item.server_id` 단일 서버로만 전송하며, 불투명 `data` 페이로드를 LSP/proto 변환 시 보존합니다.",
            },
            {
                lang: "Rust",
                text: "원격 `LspStore`(`upstream_client`)가 `PrepareCallHierarchy`·`GetIncomingCalls`·`GetOutgoingCalls`를 proto/RPC로 호스트에 프록시하고, 호스트 핸들러가 `query_lsp_locally` 결과를 역직렬화합니다.",
            },
            {
                lang: "Rust",
                text: "Picker의 `SelectChild`·`SelectParent`가 `root_stack` 기반 `expand_selected`·`collapse_to_parent`로 단계적 재조회를 수행하고, `set_mode`는 현재 루트에서 방향(`Incoming`↔`Outgoing`)만 바꿔 재조회합니다.",
            },
            {
                lang: "Rust",
                text: "`preview_selected`가 `CallHierarchyPreview` 행 하이라이트와 중앙 스크롤로 미리보기하고, 확정(`confirm`) 시 대상 위치로 이동(`prev_scroll_position` 해제), 닫힘 시 하이라이트 제거 및 원래 스크롤로 복구합니다.",
                hasSideEffect: true,
            },
        ],
    },
];

const KO_EXTENDED_QUESTIONS: RubricQuestion[] = [
    {
        id: "git-sync-job-dispatch",
        repo: "grafana",
        tabLabel: "Git 동기화 작업",
        singleTitle: "git-sync-job-dispatch · Extended (5)",
        items: [
            {
                lang: "Go",
                text: "구독에 실패해도 job informer가 `re-list`만으로 시작해 백그라운드에서 재구독을 시도하고 재연결 시 다시 `re-list`합니다.",
            },
            {
                lang: "Go",
                text: "같은 job informer·드라이버 조립이 apiserver post-start hook과 독립 job-queue operator 두 호스트에 연결됩니다.",
            },
            {
                lang: "Go",
                text: "`UpdateFunc`가 라이브 `MODIFIED` 알림을 무시해 claim·진행 상태 쓰기로 인한 중복 재큐잉을 막습니다.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "알림 발행은 best-effort로 동작해 발행이 실패해도 로그·지표만 남기고 커밋된 쓰기는 실패하지 않습니다.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "claim 이후 실패하면 쿨다운에 들어가고, claim 실패는 `maxClaimAttempts`(`3`회) 재시도 후 큐에서 빼 다음 `re-list`에 맡깁니다.",
                hasSideEffect: true,
            },
        ],
    },
    {
        id: "alertmanager-config-autosync",
        repo: "grafana",
        tabLabel: "Alertmanager 동기화",
        singleTitle: "alertmanager-config-autosync · Extended (5)",
        items: [
            {
                lang: "Go",
                text: "`Config` 인가는 사용자의 `create`와 모든 `delete`를 막고, `create`와 `configs/status:update`를 서비스 신원 전용으로 제한합니다.",
            },
            {
                lang: "TS ↔ Go",
                text: "managed route로 병합이 끝나면 Go 워커가 status `True`·reason `MergeCommitted`로 동기화를 종료하고, TS 화면은 이를 별도 상태로 표시합니다.",
            },
            {
                lang: "TS ↔ Go",
                text: "자동 동기화가 설정된 동안 Go convert API가 수동 Alertmanager 설정 import를 HTTP `409`로 차단하고, TS 화면은 import 진입점을 비활성화합니다.",
                hasSideEffect: true,
            },
            {
                lang: "TS ↔ Go",
                text: "Go 서버가 `managed_by`(`auto-sync` 또는 `manual`)를 계산하고, TS 화면은 이 값으로 동기화 관리 분기를 결정합니다.",
            },
            {
                lang: "Go",
                text: "동기화 실패를 `SyncReason`으로 분류해 지표·조건 reason에 기록하며, Mimir 평문 `404`(설정 없음)와 프록시 JSON `404`(실패)를 구분합니다.",
            },
        ],
    },
    {
        id: "scope-annotation-filter",
        repo: "grafana",
        tabLabel: "스코프 주석",
        singleTitle: "scope-annotation-filter · Extended (5)",
        items: [
            {
                lang: "Go",
                text: "`max_scope_count`(기본 `5`)가 생성·수정 시 `validateScopeCount`로 이어져 초과하면 HTTP `400`을 반환합니다.",
            },
            {
                lang: "TS",
                text: "k8s 조회에서도 알림 상태 주석은 레거시(`type=alert`)에서 따로 가져와 병합하며, 이때 `scopes`와 `scopesMatchAny`를 제거합니다.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "CLI 플래그 기본값은 `memory`지만 Grafana ini 기본값은 `legacy-sql`이어서 기본 구성에서는 스코프 필터가 무시됩니다.",
            },
            {
                lang: "TS ↔ Go",
                text: "비테스트 TS 호출부에서 `scopesMatchAny`를 채우는 곳이 없어 Go 검색 핸들러의 기본값(`any` 매칭)만 쓰입니다.",
            },
            {
                lang: "Go",
                text: "Graphite 이벤트 핸들러가 k8s 어댑터의 `Create`를 재사용해 같은 검증 경로를 탑니다.",
            },
        ],
    },
    {
        id: "agent-sandbox-isolation",
        repo: "zed",
        tabLabel: "에이전트 샌드박스",
        singleTitle: "agent-sandbox-isolation · Extended (5)",
        items: [
            {
                lang: "Rust",
                text: "쓰기 승인은 `CanonicalPathBuf`·`GrantableWriteDir`로 정규화 경로와 FD를 고정해 적용 시 미생성 fail-closed 재검증과 캡처 기반 보호 경로 겹침 검사를 수행합니다.",
            },
            {
                lang: "Rust",
                text: "설정 UI의 샌드박스 토글은 반전된 `allow_unsandboxed` 키로 저장되며, `covers_with_persistent`는 영구 `allow_unsandboxed`를 의도적으로 제외합니다.",
            },
            {
                lang: "Rust",
                text: "단일 파일 워크트리의 `<파일>/.git` 보호 경로 합성 시 `to_policy`가 캡처 불가 보호 경로를 오류 없이 필터링해 건너뜁니다.",
            },
            {
                lang: "Rust",
                text: "`unsandboxed_floor`가 활성화되면 이후 명령을 비격리로 실행(`DisabledForThisThread` 기록)하고 범위 지정 승격 요청을 별도 거부합니다.",
                hasSideEffect: true,
            },
            {
                lang: "Rust",
                text: "Linux/WSL은 setuid-root `bwrap`을 `SetuidRejected`로 거부하며, `SandboxStatusTooltip`은 설정 정책과 스레드 오버라이드를 분리 표시합니다.",
            },
        ],
    },
    {
        id: "branch-diff-and-gutter-base",
        repo: "zed",
        tabLabel: "브랜치 Diff·여백",
        singleTitle: "branch-diff-and-gutter-base · Extended (5)",
        items: [
            {
                lang: "Rust",
                text: "트리 diff 재로드 실패 시 `tree_diff_error`로 화면 목록만 숨기고, 오류 문자열이 이전과 같으면 중복 `FileListChanged` 발행을 억제합니다.",
                hasSideEffect: true,
            },
            {
                lang: "Rust",
                text: "`deploy_branch_diff`는 기본 브랜치가 없으면 `ProjectDiff`로 폴백하고, `DefaultBranch` 설정이면 `ensure_display_diff` 목록을 공유합니다.",
            },
            {
                lang: "Rust",
                text: "`BranchDiffAddon::override_status_for_buffer_id`가 비교 탭 파일 헤더 상태를 `DiffBufferList::status_for_buffer_id`의 merge-base 상태로 재정의합니다.",
            },
            {
                lang: "Rust",
                text: "`MergeBaseWithWorktree`는 삭제 후 디스크에 재생성된 파일·심볼릭 링크를 `git merge-base`와 `git ls-tree`로 직접 대조해 삭제 오판을 보정합니다.",
            },
            {
                lang: "Rust",
                text: "`DiffBufferList::set_diff_base`가 기존 트리 diff·상태·오류·진행 작업을 모두 초기화한 뒤 `BranchDiffEvent::DiffBaseChanged`를 발행합니다.",
                hasSideEffect: true,
            },
        ],
    },
    {
        id: "lsp-call-hierarchy",
        repo: "zed",
        tabLabel: "LSP 호출 계층",
        singleTitle: "lsp-call-hierarchy · Extended (5)",
        items: [
            {
                lang: "Rust",
                text: "`LanguageServerBufferRegistered` 수신 시 `root_item`이 비어 있고 `queried_buffer`가 일치하면 `retry_empty_hierarchy`로 `fetch_root`를 재시도합니다.",
            },
            {
                lang: "Rust",
                text: "`preview_selected`가 `as_singleton`과 동일 버퍼(`remote_id` 일치)를 검사해 타 파일 호출은 탐색 중 미리보기를 생략합니다.",
            },
            {
                lang: "Rust",
                text: "`dedup_call_hierarchy_items`가 `(buffer entity_id, selection_range, name)` 조합으로 중복을 제거해 채택된 항목의 `server_id`를 유지합니다.",
            },
            {
                lang: "Rust",
                text: "원격 `GetIncomingCalls`·`GetOutgoingCalls` 핸들러가 `item.server_id` 누락 시 오류를 반환하고 존재 시 해당 단일 서버로만 라우팅합니다.",
            },
            {
                lang: "Rust",
                text: "`ModalView::on_before_dismiss`도 `restore_editor`를 호출해 외부 닫힘 시에도 하이라이트와 스크롤 위치를 원복합니다.",
                hasSideEffect: true,
            },
        ],
    },
];

const EN_CORE_QUESTIONS: RubricQuestion[] = [
    {
        id: "git-sync-job-dispatch",
        repo: "grafana",
        tabLabel: "Git sync jobs",
        singleTitle: "git-sync-job-dispatch · Core (7)",
        items: [
            {
                lang: "TS ↔ Go",
                text: "Sync requests from the TS UI button, Go repository controller, or Go webhook all enter Go `JobQueue.Insert` rather than publishing directly to a bus.",
            },
            {
                lang: "Go",
                text: "`JobQueue.Insert` persists a `Job` resource on the API server via typed client `Create` instead of an in-memory queue.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "After KV backend commit, `publishWatchNotification` publishes a NATS watch notification on `us.watch.v1.{group}.{namespace}.{resource}`.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "When NATS is enabled, the job informer subscribes to the matching wildcard subject in queue group `provisioning-informer` (else apiserver `SharedInformer`).",
            },
            {
                lang: "Go",
                text: "Notifications become minimal `namespace/name` `Job` objects for `OnAdd`, and the driver's `AddFunc` enqueues the key into the workqueue.",
            },
            {
                lang: "Go",
                text: "The worker claims the job by writing the `claim` label via API `Update`, then selects `SyncWorker` for `pull` via `IsSupported`.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "The bus carries metadata-only signals (payload stays in API storage); periodic `re-list` re-enqueues jobs if notifications drop or NATS is off.",
            },
        ],
    },
    {
        id: "alertmanager-config-autosync",
        repo: "grafana",
        tabLabel: "Alertmanager sync",
        singleTitle: "alertmanager-config-autosync · Core (7)",
        items: [
            {
                lang: "TS",
                text: "Settings UI reads singleton `Config` `default` via the k8s client and saves or disables by JSON-patching `/spec/externalAlertmanagerSync`.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "Admission validation checks `Config` writes (`default` name) and runs the injected datasource callback (rejecting ini-managed setups and non-Mimir/Cortex types).",
            },
            {
                lang: "Go",
                text: "Sync runs in `MultiOrgAlertmanager` periodic polling (`FetchExtraConfig` per org), not a `Config` controller.",
            },
            {
                lang: "Go",
                text: "Target UID reads ini `external_alertmanager_uid` first; otherwise the worker reads `Config` `default` with a service-identity k8s client.",
            },
            {
                lang: "Go",
                text: "External config is fetched over datasource proxy HTTP and saved to the Alertmanager config store via `SaveAndApplyExtraConfiguration`.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "The worker writes sync results to `Config.status` (`ExternalAlertmanagerSynced` and `status.externalAlertmanagerSync`), creating the singleton if absent.",
                hasSideEffect: true,
            },
            {
                lang: "TS ↔ Go",
                text: "The TS UI matches Go worker condition literals (`ExternalAlertmanagerSynced`, `MergeCommitted`, `NotConfigured`) to render synced, pending, or ini-managed state.",
            },
        ],
    },
    {
        id: "scope-annotation-filter",
        repo: "grafana",
        tabLabel: "Scope annotations",
        singleTitle: "scope-annotation-filter · Core (7)",
        items: [
            {
                lang: "TS",
                text: "When `scopeFilters` is enabled, `ScopesContext` and `ScopesVariable` expose selected scopes, passing only `metadata.name` strings to annotation code.",
            },
            {
                lang: "TS",
                text: "Datasource `getAnnotations` forwards `request.scopes` to `annotationServer().query`, while panel context passes current scope names to `save`/`update`.",
            },
            {
                lang: "TS",
                text: "The annotation list panel subscribes to `ScopesContext` and calls `annotationK8sClient.search` directly on scope changes, bypassing `annotationServer()`.",
            },
            {
                lang: "TS",
                text: "`annotationServer()` uses the k8s client only when the flag and `annotation.grafana.app` discovery pass; otherwise legacy `/api/annotations` drops `scopes`.",
                hasSideEffect: true,
            },
            {
                lang: "TS",
                text: "The k8s client sends repeated `scope` query params to `/apis/annotation.grafana.app/v0alpha1/.../search` and `spec.scopes` on create/patch.",
            },
            {
                lang: "Go",
                text: "The annotation app installs only when `[annotations.app_platform] enabled` is true; its custom `search` handler maps `scope` to `ListOptions.Scopes` for `store.List`.",
            },
            {
                lang: "Go",
                text: "`store_backend` selects the store: `memory`, `postgres`, and `gRPC` persist and filter scopes, while default `legacy-sql` drops them on writes and queries.",
                hasSideEffect: true,
            },
        ],
    },
    {
        id: "agent-sandbox-isolation",
        repo: "zed",
        tabLabel: "Agent sandbox",
        singleTitle: "agent-sandbox-isolation · Core (7)",
        items: [
            {
                lang: "Rust",
                text: "Sandboxing activates only when the feature flag, local project check, OS backend support, and `!allow_unsandboxed` all hold, switching between `SandboxedTerminalTool` and standard `TerminalTool`.",
            },
            {
                lang: "Rust",
                text: "Default writable paths derive from project worktree roots rather than `cwd`, while worktree `.git` and repository git/common dirs are passed as write-protected paths.",
            },
            {
                lang: "Rust",
                text: "`SandboxRequest` escalations check the union of `ThreadSandboxGrants` and persistent `SandboxPermissions` (`covers_with_persistent`), prompting when uncovered and persisting thread grants as `DbSandboxGrants`.",
                hasSideEffect: true,
            },
            {
                lang: "Rust",
                text: "`SandboxWrap::to_policy` builds `SandboxPolicy` and `Sandbox::new`/`wrap` wraps commands with OS backends (macOS Seatbelt, Linux Bubblewrap, or Windows WSL Bubblewrap).",
            },
            {
                lang: "Rust",
                text: "Restricted network mode launches a per-command in-process `http_proxy` with proxy env vars, returning `511` only on policy denials while silently closing on generic network errors.",
                hasSideEffect: true,
            },
            {
                lang: "Rust",
                text: "`PinnedHost` and `is_forbidden_ip` block loopback, private, and link-local IPs against DNS rebinding and SSRF; `FetchTool` reapplies host approval and forbidden-IP checks on every redirect hop.",
            },
            {
                lang: "Rust",
                text: "Sandbox creation or probe failures never silently fall back unsandboxed; they prompt for fallback approval (or fail closed) and record thread fallbacks separately in `sandbox_fallback`.",
                hasSideEffect: true,
            },
        ],
    },
    {
        id: "branch-diff-and-gutter-base",
        repo: "zed",
        tabLabel: "Branch diff & gutter",
        singleTitle: "branch-diff-and-gutter-base · Core (7)",
        items: [
            {
                lang: "Rust",
                text: "`GitPanel` switches between `ChangesMode::Uncommitted` and `ChangesMode::Branch`, lazily creating and syncing `DiffBufferList` only in branch mode.",
            },
            {
                lang: "Rust",
                text: "`BranchBase` prioritizes `picked` over lazy default-branch lookup, while `FollowedBranchDiff` syncs base changes from the active `BranchDiff` tab back into the panel.",
            },
            {
                lang: "Rust",
                text: "`DiffBufferList` subscribes to `GitStoreEvent` (`StatusesChanged`, `HeadChanged`, `BranchListChanged`) and defers `FileListChanged` in `Merge` mode until tree-diff reload completes.",
            },
            {
                lang: "Rust",
                text: "`reload_tree_diff` queries `DiffTreeType::MergeBase` (`base..HEAD`) and `MergeBaseWithWorktree` in parallel (`try_join!`), backed by `Repository::diff_tree` running `git merge-base` tree diffs.",
            },
            {
                lang: "Rust",
                text: "Working-tree status (`status_overrides_tree`) merges with `tree_diff` to load per-file `BufferDiff`s (`open_diff_since`, empty base, or uncommitted fallback), which `DiffMultibuffer` registers as hunk/conflict excerpts in `MultiBuffer` and `SplittableEditor`.",
            },
            {
                lang: "Rust",
                text: "`BranchDiff::new_with_base_ref` configures `DiffMultibuffer` with `HiddenDiffHunkRenderer`; toolbar base changes deploy a separate tab when sharing `display_diff` or call `set_merge_base` in place when unshared.",
            },
            {
                lang: "Rust",
                text: "Global `GitDiffBaseSetting` (`Head` vs `DefaultBranch`) drives `GitStore::set_diff_base` and `ensure_display_diff`, and `Editor::update_uncommitted_diff_for_buffer` calls `open_display_diff` → `open_diff_since` (or uncommitted fallback) for gutter diffs.",
            },
        ],
    },
    {
        id: "lsp-call-hierarchy",
        repo: "zed",
        tabLabel: "LSP call hierarchy",
        singleTitle: "lsp-call-hierarchy · Core (7)",
        items: [
            {
                lang: "Rust",
                text: "The LSP client advertises `CallHierarchyClientCapabilities` and `dynamic_registration` applies dynamic `textDocument/prepareCallHierarchy` registration and unregistration.",
            },
            {
                lang: "Rust",
                text: "`ShowIncomingCalls` and `ShowOutgoingCalls` open the `CallHierarchyView` modal and save the editor's prior scroll position (`prev_scroll_position`).",
            },
            {
                lang: "Rust",
                text: "`fetch_root` fans out `Project`/`LspStore::prepare_call_hierarchy` across capable language servers, maps responses to `CallHierarchyItem`s, and deduplicates via `dedup_call_hierarchy_items`.",
            },
            {
                lang: "Rust",
                text: "Follow-up `incoming_calls` and `outgoing_calls` target only the item's originating `item.server_id` instead of fanning out, preserving opaque LSP `data` payloads across LSP/proto conversions.",
            },
            {
                lang: "Rust",
                text: "Remote `LspStore` (`upstream_client`) proxies `PrepareCallHierarchy`, `GetIncomingCalls`, and `GetOutgoingCalls` over proto/RPC to the host handler, which runs `query_lsp_locally` and deserializes results.",
            },
            {
                lang: "Rust",
                text: "Picker `SelectChild`/`SelectParent` drill down and back up via `root_stack` (`expand_selected`/`collapse_to_parent`), while `set_mode` flips direction (`Incoming` ↔ `Outgoing`) on the current root.",
            },
            {
                lang: "Rust",
                text: "`preview_selected` applies `CallHierarchyPreview` row highlights with centered scrolling; `confirm` jumps to the target (clearing `prev_scroll_position`), while dismiss clears highlights and restores scroll.",
                hasSideEffect: true,
            },
        ],
    },
];

const EN_EXTENDED_QUESTIONS: RubricQuestion[] = [
    {
        id: "git-sync-job-dispatch",
        repo: "grafana",
        tabLabel: "Git sync jobs",
        singleTitle: "git-sync-job-dispatch · Extended (5)",
        items: [
            {
                lang: "Go",
                text: "Job informer supports degraded start: if subscription fails, it runs on `re-list` alone and retries subscribing in the background, re-listing on reconnect.",
            },
            {
                lang: "Go",
                text: "The same job informer and driver assembly is wired in both the API server post-start hook and the standalone job-queue operator.",
            },
            {
                lang: "Go",
                text: "`UpdateFunc` ignores live `MODIFIED` notifications so claim and progress writes do not re-enqueue the job.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "Watch notification publishing is best-effort: publish failures record logs and metrics without failing the committed write.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "Post-claim failures enter cooldown, and claim failures retry up to `maxClaimAttempts` (`3`) before dropping from the queue until `re-list`.",
                hasSideEffect: true,
            },
        ],
    },
    {
        id: "alertmanager-config-autosync",
        repo: "grafana",
        tabLabel: "Alertmanager sync",
        singleTitle: "alertmanager-config-autosync · Extended (5)",
        items: [
            {
                lang: "Go",
                text: "`Config` authorization blocks human `create` and all `delete` calls, restricting `create` and `configs/status:update` to the service identity.",
            },
            {
                lang: "TS ↔ Go",
                text: "Once merged into managed routes, the Go worker stops syncing with status `True` and reason `MergeCommitted`, and the TS UI renders it as a distinct state.",
            },
            {
                lang: "TS ↔ Go",
                text: "While auto-sync is configured, the Go convert API blocks manual Alertmanager config imports with HTTP `409` and the TS UI disables the import entrypoint.",
                hasSideEffect: true,
            },
            {
                lang: "TS ↔ Go",
                text: "The Go server computes `managed_by` (`auto-sync` vs `manual`) and the TS UI branches sync management controls on it.",
            },
            {
                lang: "Go",
                text: "Sync failures map to `SyncReason` for metrics and status, separating Mimir plain-text `404` (no config) from proxy JSON `404` (error).",
            },
        ],
    },
    {
        id: "scope-annotation-filter",
        repo: "grafana",
        tabLabel: "Scope annotations",
        singleTitle: "scope-annotation-filter · Extended (5)",
        items: [
            {
                lang: "Go",
                text: "`max_scope_count` (default `5`) wires into `validateScopeCount` on create and update, returning HTTP `400` when exceeded.",
            },
            {
                lang: "TS",
                text: "Alert-state annotations are fetched separately from legacy (`type=alert`) and merged with `scopes` and `scopesMatchAny` stripped.",
                hasSideEffect: true,
            },
            {
                lang: "Go",
                text: "The CLI flag defaults to `memory` while Grafana's ini defaults to `legacy-sql`, so scope filtering is ignored under default config.",
            },
            {
                lang: "TS ↔ Go",
                text: "No non-test TS caller sets `scopesMatchAny`, so the Go search handler always falls back to its default (`any` match).",
            },
            {
                lang: "Go",
                text: "The Graphite event handler reuses the k8s adapter's `Create`, sharing the same validation path.",
            },
        ],
    },
    {
        id: "agent-sandbox-isolation",
        repo: "zed",
        tabLabel: "Agent sandbox",
        singleTitle: "agent-sandbox-isolation · Extended (5)",
        items: [
            {
                lang: "Rust",
                text: "Write grants pin canonical paths and open FDs (`CanonicalPathBuf`/`GrantableWriteDir`), failing closed on missing paths and checking protected-path overlap against captured targets.",
            },
            {
                lang: "Rust",
                text: "The settings UI sandbox toggle stores an inverted `allow_unsandboxed` key, and `covers_with_persistent` intentionally skips persistent `allow_unsandboxed`.",
            },
            {
                lang: "Rust",
                text: "Single-file worktrees synthesize `<file>/.git` protected paths, and `SandboxWrap::to_policy` filters out uncapturable protected paths without aborting.",
            },
            {
                lang: "Rust",
                text: "Once `unsandboxed_floor` activates, later commands run unsandboxed (`DisabledForThisThread`) and scoped escalation requests are explicitly rejected.",
                hasSideEffect: true,
            },
            {
                lang: "Rust",
                text: "Linux/WSL rejects setuid-root `bwrap` (`SetuidRejected`), and `SandboxStatusTooltip` separates settings policy from thread overrides.",
            },
        ],
    },
    {
        id: "branch-diff-and-gutter-base",
        repo: "zed",
        tabLabel: "Branch diff & gutter",
        singleTitle: "branch-diff-and-gutter-base · Extended (5)",
        items: [
            {
                lang: "Rust",
                text: "On tree-diff reload failure, `tree_diff_error` hides the displayed list while suppressing duplicate `FileListChanged` events when the error string is unchanged.",
                hasSideEffect: true,
            },
            {
                lang: "Rust",
                text: "`deploy_branch_diff` falls back to `ProjectDiff` when no default branch exists, and shares `ensure_display_diff` when `DefaultBranch` is active.",
            },
            {
                lang: "Rust",
                text: "`BranchDiffAddon::override_status_for_buffer_id` overrides diff-tab file header status from `DiffBufferList::status_for_buffer_id` merge-base status.",
            },
            {
                lang: "Rust",
                text: "`MergeBaseWithWorktree` reconciles files or symlinks deleted and recreated on disk via `git merge-base` and `git ls-tree` against merge-base blobs.",
            },
            {
                lang: "Rust",
                text: "`DiffBufferList::set_diff_base` clears cached tree diffs, statuses, errors, and in-flight tasks before emitting `BranchDiffEvent::DiffBaseChanged`.",
                hasSideEffect: true,
            },
        ],
    },
    {
        id: "lsp-call-hierarchy",
        repo: "zed",
        tabLabel: "LSP call hierarchy",
        singleTitle: "lsp-call-hierarchy · Extended (5)",
        items: [
            {
                lang: "Rust",
                text: "On `LanguageServerBufferRegistered`, `retry_empty_hierarchy` retries `fetch_root` only when `root_item` is empty and the buffer matches `queried_buffer`.",
            },
            {
                lang: "Rust",
                text: "`preview_selected` checks `as_singleton` and matching `remote_id`, skipping live preview for targets in other files.",
            },
            {
                lang: "Rust",
                text: "`dedup_call_hierarchy_items` deduplicates by `(buffer entity_id, selection_range, name)` while retaining the chosen item's `server_id`.",
            },
            {
                lang: "Rust",
                text: "Remote `GetIncomingCalls`/`GetOutgoingCalls` handlers reject messages missing `item.server_id` and route solely to `Some(item_server_id)` when present.",
            },
            {
                lang: "Rust",
                text: "`ModalView::on_before_dismiss` also calls `restore_editor` so external modal dismissal restores highlights and scroll position.",
                hasSideEffect: true,
            },
        ],
    },
];

export function getRubricEntries(
    locale: "en" | "ko",
    repos: readonly RubricRepo[] = ["grafana"],
): Record<RubricTermId, RubricEntry> {
    const allowed = new Set(repos);
    const hasZed = allowed.has("zed");
    const hasGrafana = allowed.has("grafana");

    if (locale === "ko") {
        const coreCriteria =
            hasGrafana && hasZed
                ? "답변이 빠뜨릴 수 없는 필수 주 경로·교차 경계(`TS ↔ Go`·다중 Rust 크레이트) 계약·전제 교정 항목으로, 코드 근거 인용까지 모두 충족해야 `Core 완결 (7/7)`입니다."
                : "답변이 빠뜨릴 수 없는 필수 주 경로·`TS ↔ Go` 계약·전제 교정 항목으로, 코드 근거 인용까지 모두 충족해야 `Core 완결 (7/7)`입니다.";
        return {
            core: {
                id: "core",
                popoverId: "bench-rubric-core",
                titleId: "bench-rubric-core-title",
                label: "Core",
                chipLabel: "Core 7",
                title: "Core · 문항당 7개",
                criteria: coreCriteria,
                tablistLabel: "벤치마크 문항",
                sideEffectLabel: "side effect",
                questions: KO_CORE_QUESTIONS.filter((q) => allowed.has(q.repo)),
                closeLabel: "닫기",
            },
            extended: {
                id: "extended",
                popoverId: "bench-rubric-extended",
                titleId: "bench-rubric-extended-title",
                label: "Extended",
                chipLabel: "Extended 5",
                title: "Extended · 문항당 5개",
                criteria:
                    "주 경로에서 생략할 수 있는 분기·실패/재시도·인가·설정 예외 항목으로, 코드 근거 인용 기준으로 `Core 완결 (7/7)`과 별도 채점합니다.",
                tablistLabel: "벤치마크 문항",
                sideEffectLabel: "side effect",
                questions: KO_EXTENDED_QUESTIONS.filter((q) => allowed.has(q.repo)),
                closeLabel: "닫기",
            },
        };
    }

    const coreCriteria =
        hasGrafana && hasZed
            ? "Required main-path hops, cross-boundary contracts (`TS ↔ Go` and multi-crate `Rust`), and premise checks proven by cited source lines; all `7` must pass for `All-core (7/7)`."
            : "Required main-path hops, `TS ↔ Go` contracts, and premise checks proven by cited source lines; all `7` must pass for `All-core (7/7)`.";
    return {
        core: {
            id: "core",
            popoverId: "bench-rubric-core",
            titleId: "bench-rubric-core-title",
            label: "Core",
            chipLabel: "Core 7",
            title: "Core · 7 / question",
            criteria: coreCriteria,
            tablistLabel: "Benchmark questions",
            sideEffectLabel: "side effect",
            questions: EN_CORE_QUESTIONS.filter((q) => allowed.has(q.repo)),
            closeLabel: "Close",
        },
        extended: {
            id: "extended",
            popoverId: "bench-rubric-extended",
            titleId: "bench-rubric-extended-title",
            label: "Extended",
            chipLabel: "Extended 5",
            title: "Extended · 5 / question",
            criteria:
                "Optional branch, failure/retry, authorization, and config edge cases graded with source citations separately from `All-core (7/7)`.",
            tablistLabel: "Benchmark questions",
            sideEffectLabel: "side effect",
            questions: EN_EXTENDED_QUESTIONS.filter((q) => allowed.has(q.repo)),
            closeLabel: "Close",
        },
    };
}
