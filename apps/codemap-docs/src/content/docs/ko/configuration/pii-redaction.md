---
title: PII 마스킹
description: 기본 인증정보 마스킹 동작, 커스텀 규칙별 출력 예시, 내장 PII 유형 90종 목록입니다.
---

## 기본 설정

`[output].is_redact_enabled`의 기본값은 `true`입니다. MCP 응답에서 감지한 민감값을 줄마다 따로 가립니다. 한 줄에서 가릴 부분이 `10`바이트 이상이면 `[REDACTED]`로, 그보다 짧으면 바이트당 `*` 하나로 바꿉니다. 줄바꿈은 유지되고 응답 크기는 늘지 않습니다.

- **API 키·토큰**: AWS(`AKIA*`, `ASIA*`), GitHub(`ghp_*`, `github_pat_*`), OpenAI(`sk-*`), Google(`AIza*`), Slack(`xox*`), Stripe, GitLab, npm, SendGrid, JWT(`eyJ*`)
- **인증 헤더·URL·개인키**: `Authorization` / `Bearer` / `Basic` 헤더, URL 내 비밀번호(`scheme://user:********@host`), 웹훅 URL, PEM 개인키 블록
- **민감 필드 값**: `api_key`, `token`, `password`, `passwd`, `pwd`, `secret`, `secret_key`, `private_key`, `access_key`, `access_key_id`로 끝나는 설정·코드 키(대소문자·구분자 무관)
- **개인정보(`[output.redact].pii_entities`)**: 기본값은 `[]`(비활성)이므로 이메일·카드번호·주민등록번호 같은 일반 PII는 필요한 유형을 추가했을 때만 가립니다.

## 마스킹 출력 예시

[설정 플레이그라운드](/ko/playground/)에서 마스킹 예시를 확인할 수 있습니다.

### 1. 기본 설정 출력 (`is_redact_enabled = true`, `pii_entities = []`)

원본 파일 (`pkg/services/notifications/mailer.go`, `conf/defaults.ini`):

```go
admin_password = "admin"
secret_key     = "SW2YcwTIb9zpOO5EhMmB8x7K"
github_token   = "ghp_7xQm9Lp2Vw4Kz8Rn1Yt6Bc3Df5Hj0Su2Ae4"
auth_header    = "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.grafana.sig"
db_url         = "postgres://grafana:s3cr3tPass!@10.24.8.15:5432/grafana"
pem_key        = "-----BEGIN PRIVATE KEY-----\nMIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgw...\n-----END PRIVATE KEY-----"
from_address   = "alerts@grafana.example.com"
kr_rrn         = "900101-1234567"
```

기본 설정에서 `read` / `search` / `grep` 출력 일부:

```go
admin_password = "*****"
secret_key     = "[REDACTED]"
github_token   = "[REDACTED]"
auth_header    = "Authorization: Bearer [REDACTED]"
pem_key        = "[REDACTED]"
from_address   = "alerts@grafana.example.com"
kr_rrn         = "900101-1234567"
```

### 2. 내장 PII 유형 활성화 (`pii_entities`)

[아래 설정](#커스텀-설정)을 적용하면 같은 숫자라도 `postalCode`에서는 가리고 `timeoutMs`에서는 그대로 둡니다. URL 비밀번호와 호스트에는 규칙이 겹쳐 두 부분을 한꺼번에 가립니다.

```go
// 입력 원문:
// db_url       = "postgres://grafana:s3cr3tPass!@10.24.8.15:5432/grafana"
// from_address = "alerts@grafana.example.com"
// kr_rrn       = "900101-1234567"
// billing_card = "4532-0151-1283-0366"
// postalCode   = "10115"
// timeoutMs    = 10115

db_url       = "postgres://grafana:[REDACTED]:5432/grafana"
from_address = "[REDACTED]"
kr_rrn       = "[REDACTED]"
billing_card = "[REDACTED]"
postalCode   = "*****"
timeoutMs    = 10115
```

### 3. 민감 필드·사용자 정규식·예외 규칙 적용

`sensitive_fields`는 대소문자와 `_`, `-` 같은 구분자를 무시합니다. 아래 규칙의 `(?P<secret>...)`은 `glsa_` 뒤의 문자열만 가립니다. 예외는 규칙 ID와 캡처한 값이 모두 일치할 때만 적용됩니다. 다른 규칙은 여전히 적용되므로 필드명이 `token`으로 끝나면 이 예외가 있어도 값이 가려집니다.

```go
// 입력 원문:
// webhook_signing_key = "whsec_live_98a7bc65d4ef3210"
// service_ref         = "glsa_8Kp2Lm9Qx4Vz7Rn1Yt6Bc3Df5Hj0Su2A"
// dev_ref             = "glsa_00000000000000000000000000000000"
// local_sender        = "admin@grafana.localhost"
// prod_sender         = "oncall@grafana.example.com"

webhook_signing_key = "[REDACTED]"
service_ref         = "glsa_[REDACTED]"
dev_ref             = "glsa_00000000000000000000000000000000"
local_sender        = "admin@grafana.localhost"
prod_sender         = "[REDACTED]"
```

## 커스텀 설정

한 저장소에만 적용하려면 `.codemap/config.toml`에, 모든 저장소에 적용하려면 `$CODEMAP_HOME/config.toml`(기본 `~/.codemap/config.toml`)에 다음 설정을 넣으세요. 저장소에 지정한 각 배열은 해당 전역 배열을 대체합니다. `[]`를 지정하면 목록을 비웁니다.

```toml
[output]
is_redact_enabled = true # false로 바꾸면 인증정보·PII 마스킹 전체 비활성화

[output.redact]
pii_entities = ["EMAIL_ADDRESS", "IP_ADDRESS", "CREDIT_CARD", "KR_RRN", "DE_PLZ"]
sensitive_fields = ["internalCredential", "webhookSigningKey"]

# 규칙 ID는 custom.으로 시작하고 서로 달라야 합니다.
rules = [
  { id = "custom.service-token", pattern = 'glsa_(?P<secret>[A-Za-z0-9_]{16,})' }
]

# PII 규칙 ID 형식: pii.<소문자-하이픈-이름>
exceptions = [
  { rule_id = "pii.email-address", value = "admin@grafana.localhost" },
  { rule_id = "custom.service-token", value = "00000000000000000000000000000000" }
]
```

## 내장 PII 유형

| 범위 | 유형 이름 |
| --- | --- |
| 국제 공통 | `CREDIT_CARD`, `CRYPTO`, `DATE_TIME`, `EMAIL_ADDRESS`, `IBAN_CODE`, `IP_ADDRESS`, `MAC_ADDRESS`, `URL`, `UUID` |
| 호주 | `AU_ABN`, `AU_ACN`, `AU_MEDICARE`, `AU_TFN` |
| 캐나다 | `CA_POSTAL_CODE`, `CA_SIN` |
| 핀란드 | `FI_PERSONAL_IDENTITY_CODE` |
| 독일 | `DE_BSNR`, `DE_FUEHRERSCHEIN`, `DE_HANDELSREGISTER`, `DE_HEALTH_INSURANCE`, `DE_ID_CARD`, `DE_KFZ`, `DE_LANR`, `DE_PASSPORT`, `DE_PLZ`, `DE_SOCIAL_SECURITY`, `DE_TAX_ID`, `DE_TAX_NUMBER`, `DE_VAT_ID` |
| 인도 | `IN_AADHAAR`, `IN_GSTIN`, `IN_PAN`, `IN_PASSPORT`, `IN_VEHICLE_REGISTRATION`, `IN_VOTER` |
| 이탈리아 | `IT_DRIVER_LICENSE`, `IT_FISCAL_CODE`, `IT_IDENTITY_CARD`, `IT_PASSPORT`, `IT_VAT_CODE` |
| 한국 | `KR_BRN`, `KR_DRIVER_LICENSE`, `KR_FRN`, `KR_PASSPORT`, `KR_RRN` |
| 나이지리아 | `NG_NIN`, `NG_VEHICLE_REGISTRATION` |
| 필리핀 | `PH_PASSPORT`, `PH_TIN`, `PH_UMID` |
| 폴란드 | `PL_PESEL` |
| 싱가포르 | `SG_NRIC_FIN`, `SG_UEN` |
| 남아프리카공화국 | `ZA_COMPANY_REGISTRATION`, `ZA_DRIVER_LICENSE`, `ZA_ID_NUMBER`, `ZA_INCOME_TAX_NUMBER`, `ZA_LICENSE_PLATE`, `ZA_PASSPORT`, `ZA_TRAFFIC_REGISTER_NUMBER`, `ZA_VAT_NUMBER` |
| 스페인 | `ES_NIE`, `ES_NIF`, `ES_PASSPORT` |
| 스웨덴 | `SE_ORGANISATIONSNUMMER`, `SE_PERSONNUMMER` |
| 태국 | `TH_TNIN` |
| 튀르키예 | `TR_LICENSE_PLATE`, `TR_NATIONAL_ID` |
| 영국 | `UK_DRIVING_LICENCE`, `UK_NHS`, `UK_NINO`, `UK_PASSPORT`, `UK_POSTCODE`, `UK_VEHICLE_REGISTRATION` |
| 미국 | `ABA_ROUTING_NUMBER`, `MEDICAL_LICENSE`, `US_BANK_NUMBER`, `US_DRIVER_LICENSE`, `US_HEALTH_INSURANCE_MEMBER_ID`, `US_PRIOR_AUTHORIZATION_NUMBER`, `US_CLAIM_NUMBER`, `US_PRESCRIPTION_NUMBER`, `US_REFERRAL_NUMBER`, `US_PROVIDER_TAX_ID`, `US_ITIN`, `US_MBI`, `US_NPI`, `US_PASSPORT`, `US_SSN` |

## 참고 사항

- 숫자 식별자나 짧은 날짜처럼 모호한 패턴은 주변에 해당 유형을 가리키는 변수명·필드명이 있을 때만 가립니다.
- `CRYPTO`는 비트코인 주소만 다루며, 전화번호와 자유 서술 문장 속 인명·지명·기관명 인식은 지원하지 않습니다.
