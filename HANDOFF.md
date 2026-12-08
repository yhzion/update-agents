# Handoff: update-agents 이슈 도장깨기 (WIP, 2026-12-08)

워크스테이션에서 이어서 진행하기 위한 핸드오프. 이 문서만 읽고 재개할 수 있게 작성했다.

## 0. 저장소·기준

- 리포: `https://github.com/yhzion/update-agents` (Rust, edition 2024, bin `update-agents`)
- 로컬 메인 체크아웃: `/Users/youngho.jeon/yhzion/update-agents` (branch `main` @ `ee1246f`, **clean**)
- 기준선(ee1246f): `cargo test` 45/45 통과, `cargo fmt -- --check` clean
- 에픽: [#1](https://github.com/yhzion/update-agents/issues/1) — native sub-issue 24개(#2~#25) 모두 연결됨
- 열린 PR: 없음. 열린 이슈: 25개(에픽 1 + leaf 24)

## 1. 현재 원격 상태 (이미 푸시됨)

| 브랜치 | 커밋 수 | 담당 파일 | 상태 |
|---|---|---|---|
| `fix/slice-a` | 6 | `src/engine.rs` | 테스트 59/59 통과, fmt clean |
| `fix/slice-b` | 2 (1 WIP) | `src/catalog.rs` | 테스트 미확정(아래 참고) |
| `fix/slice-c` | 5 | `src/main.rs` | 테스트 50/50 통과, fmt 수정 후 clean |
| `fix/slice-d` | 0 | `src/ui.rs` | **변경 없음** — #23/#24 전부 미착수 |
| `fix/slice-e` | 9 (1 WIP) | selfupdate·install.sh·workflows·agents.d·README | 테스트 51/51 통과, fmt clean |

워크트리 경로: `/Users/youngho.jeon/yhzion/update-agents-wt-{a,b,c,d,e}` (모두 `main`에서 분기).

```bash
git fetch origin
git worktree add /path/wt-a origin/fix/slice-a   # 또는 각 브랜치 체크아웃
```

## 2. 이슈별 진행 상황

### 완료(테스트 포함, 브랜치에 반영)

| 이슈 | 브랜치 | 구현 |
|---|---|---|
| #4 sanitize UTF-8 경계 패닉 | a | char boundary 클램프 + 회귀 테스트 |
| #7 macOS group_alive | a | `ps -axo pgid=,stat=` 기반 판정 |
| #8 timeout 오버플로 | a + c | engine `checked_add`+reap / `parse_secs` 상한 86400 |
| #5 오프라인 게이트 | c | `offline_gate_blocks(ack_fd, list, network)` 추출 |
| #12 런 디렉터리 | c | lock·게이트 뒤 생성 + 14일 프루닝 |
| #20 로그 헤더 자기 적중 | a | 헤더에서 program 경로 제거 |
| #21 패닉 시 고아 updater | a | child guard + 회귀 테스트 |
| #3 opencode args | e | `["upgrade"]` |
| #6 cron 중복 | e | 꼬리 marker + `crontab -l` 실패 구분 |
| #9 `--bg` 실패 은폐 | e | cron 항목을 `--plain`으로 |
| #11 stale descriptor | e | 설치 전 `rm -f *.json` |
| #13 acknowledged 선기록 | e | 성공/거절 후 기록, canonicalize 실패 시 중단 |
| #17 tmp 심링크 선점 | e | `create_new` + 0600 + 난수 이름 |
| #10 glibc 하한·무검증 교체 | e | `ubuntu-22.04`(glibc 2.35) + `--version` 선검증·`.bak` 복원 |
| #15 비버전 릴리스 | e | release 잡 `startsWith(github.ref, 'refs/tags/v')` |

### 부분 완료 — 남은 작업 있음

**#2 process_absent fail-open (branch b)** — 커밋 `95dd5b7`: 공백 런 파싱, truncation fail-closed, `-axww` 적용. WIP 커밋 `4dc3858`에 #14 catalog 행(exec 비트 `access(X_OK)` 정렬, 리더 조인 데드라인) 포함.
- 남은 일: 이 브랜치 `cargo test` 결과 미확인(마지막 실행이 취소됨). 반드시 재실행할 것.
- 수용 기준 재현: `sleep 40`을 띄우고 `--list`에서 `state: blocked` 확인.

**#14 출력 정제 묶음** — engine 행(a: `3b039ab`, 실패 메시지 헤더 스킵·C1 제거·summary 정제·clip 가드), catalog 행(b: WIP), main 행(c: `6091ca5`, `spec_lines`/`one_line`로 `--list` 정제) 완료.
- 남은 일: TUI 경로 확인은 #24와 함께 봐야 함.

**#19 `--timeout` 문서** — `6091ca5`에서 help 첫 줄은 "at most 86400"으로 고쳤으나, **"per phase" 문구는 아직 없음**. main.rs 1263행 근처를 "per phase (before probe, update, after probe); each phase adds up to 15s grace"로 고칠 것.

**#18 chore 묶음 (branch e)** — 완료: `agents.d/agent.json`(id/program `agent`) 추가, release.yml ubuntu-22.04.
- 남은 일: (a) `.github/workflows/ci.yml` **없음** — test+clippy+fmt 잡 추가; (b) `agents.d/cursor-agent.json` **아직 존재** — `agent`와 중복이므로 제거하거나 id 유지 결정; (c) README caveat(droid standalone 전용, cline/crush nvm prefix) 미기재; (d) 설치 디렉터리의 `agy.<난수>.old` 잔여물은 **현재 이 맥에 없음**(`~/.local/bin`에 `agy` 252MB 본체만 존재) — 다른 호스트라면 재확인.

### 미착수

**#23 TEXT_CAP vs MAX_MESSAGE_CHARS (branch d)** — 설계만 확정: `copy_capped` 후 잘린 값끼리 비교하거나 `TEXT_CAP >= 512`. 300자 메시지에서 틱당 복사 1회 회귀 테스트 필요.

**#24 UI 묶음 (branch d)** — 10개 하위 항목 전부 미착수. 목록은 이슈 본문 참고.
- 주의: `ui.rs:127-132` + `main.rs:1122-1135` HUP 항목은 파일 소유권이 갈린다. main.rs를 만지는 쪽이 a/c/e와 충돌하지 않도록 **단일 소유자**로 처리할 것.

**#16 report.json 허위 로그 경로 (branch a)** — `write_report`의 `before_log`/`after_log`가 여전히 `spec.version` 유무만 보고 경로를 만든다(`exists()` 필터 없음). `log`도 동일. 이슈 수용 기준 미충족.

**#22 terminate reap (branch a)** — `terminate()`에 `reap_deadline` 루프(`try_wait`)가 추가되어 있으나, KILL_GRACE 후 `child.wait()` 최종 호출이 있는지 확인 필요. 없으면 좀비가 남는다.

**#25 런 디렉터리 mode (branch a)** — `DirBuilder.mode(0o700)`만 있고 생성 후 `set_permissions` 강제가 **없음**. 기존 0777 디렉터리 시나리오 미해결.

**#6 잔여: 레거시 cron 마이그레이션 (branch e)** — 구버전이 만든 "marker 별도 줄 + `--bg` 항목"이 새 필터에 걸리지 않아 첫 재실행 시 중복이 남는다. install.sh에 레거시 패턴 필터 + stub-crontab 픽스처 테스트 추가.

## 3. 재개 절차

```bash
cd /Users/youngho.jeon/yhzion/update-agents
git fetch origin
# 각 브랜치를 워크트리로 받는다
for s in a b c d e; do
  git worktree add ../update-agents-wt-$s origin/fix/slice-$s 2>/dev/null || \
    git -C ../update-agents-wt-$s checkout fix/slice-$s
done
```

브랜치별 게이트(머지 전 필수):

```bash
cd ../update-agents-wt-X
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

워크트리 미착수분 처리 순서 제안: d(#23→#24) → a(#16→#22→#25) → e(#18 ci/README, #6 레거시) → b(테스트 확정 + #14 마무리) → c(#19 문구).

## 4. PR·병합 규약

- 커밋 메시지 `fix #N: …` 유지. 이슈 하나 = 커밋 하나(가능한 한) → PR 하나.
- PR 본문에 수용 기준 대비 실측 결과를 적는다. 재현 명령과 실제 출력 포함.
- 병합: `gh pr merge <n> --merge --delete-branch` (squash 아님 — 브랜치당 커밋 이력 보존).
- 같은 파일을 여러 브랜치가 만질 때는 **파일 단위 소유자**를 정하고, 소유자가 아닌 브랜치는 rebase로 따라간다.
- 병합 후 에픽 #1의 sub-issue가 자동 close되는지 확인. 안 되면 `gh issue close N`으로 닫고 에픽 체크리스트 갱신.

## 5. 함정 (실측)

- **경로 누출**: 서브에이전트가 상대 경로로 메인 체크아웃의 `src/catalog.rs`를 수정한 사고가 있었다. 패치는 `/tmp/leak-b-catalog.patch`에 보존했고 메인은 복원했다. 서브에이전트에는 **절대 경로**와 "이 워크트리만"을 명시할 것.
- **에이전트 모델 변경 실패**: `agent://<id>/model` 쓰기는 허용된 task agent kind만 받는다. `bunker-flash`, `datamaker/bunker-flash`, `opencodex/datamaker/bunker-flash` 모두 `Unknown agent kind`로 거부됐다. 모델 변경이 필요하면 `task` 도구로 새로 스폰할 때 지정하거나 settings의 modelRoles(`datamaker/bunker-flash:high`가 이미 등록됨)를 쓴다.
- **fmt**: c 브랜치가 help 문구 수정 후 fmt 실패 → `4a0c2d0`으로 수정 완료. 각 브랜치 게이트에서 반드시 확인.

## 6. 즉시 실행 체크리스트

1. `fix/slice-b`에서 `cargo test` 재실행 → 결과 기록. 실패 시 수정.
2. `fix/slice-d`에서 #23 구현 + 회귀 테스트, 이어서 #24 10개 항목.
3. `fix/slice-a`에서 #16 `exists()` 필터, #22 최종 `wait()`, #25 `set_permissions` 추가.
4. `fix/slice-c`에서 #19 "per phase" 문구.
5. `fix/slice-e`에서 ci.yml, cursor-agent 정리, README caveat, 레거시 cron 필터.
6. 각 브랜치 게이트 통과 후 PR 생성 → 리뷰 → 병합 → 이슈 close → 에픽 #1 close.
