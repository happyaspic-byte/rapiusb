# RapiUSB 개발 작업계획서

목표: Raspberry Pi 5에 꽂은 USB를 원격 PC의 로컬 USB처럼 제공한다. NAS나 Silex 전용 프로토콜 복제가 아니다. 장치별 단일 소유자를 보장하며 서로 다른 장치는 병렬 사용한다.

## 현장 기준선 — SSH 읽기 전용 확인

- `rapi@172.30.1.70` (rapi.local), Raspberry Pi 5 Model B Rev 1.1, RAM 8GB, 커널 `6.18.65+rpt-rpi-2712`. 루트는 `/dev/mmcblk0p2`이며 절대 공유하지 않는다.
- `lsusb` 및 sysfs: SanDisk Cruzer Blade `0781:5567`, Bus 003 Device 002, busid `3-1`, Mass Storage, `usb-storage`, USB 2.0 480 Mbit/s. 링크 속도이지 처리량이 아니다.
- `lsblk`: `/dev/sda` 28.7 GiB, `/dev/sda1` vfat, `/media/rapi/32 GB`에 마운트됨. 현재 판정은 **공유 차단**. 재삽입 시 경로와 ID를 다시 조회한다.
- `modinfo -n usbip_host`에서 `usbip-host.ko.xz` 확인. 로드 여부는 미확인. `usbip` 명령 및 동명 패키지 없음. Linux 개발 PC는 VHCI 커널 설정 확인. 원격 전송·Windows 인식·성능 미검증.

## 아키텍처

Rust Stable Cargo workspace. 필요한 모듈만 단계별 생성한다. 제어 경로는 CLI/데스크톱 → Rust 클라이언트 → 인증된 관리 API → 세션 관리자 → Linux 백엔드다. 서버는 sysfs/udev로 장치 변화를 추적한다. 웹 관리와 CLI는 같은 정책을 사용한다.

데이터 경로는 물리 USB → Pi `usbip_host` → 보호된 USB/IP 전송 → Linux `vhci_hcd` 또는 Windows 네이티브 가상 컨트롤러다. 초기 URB 전송은 커널에 맡긴다. Rust 관리 서버는 데이터를 복사하지 않는다. 기본 TCP 3240은 직접 노출하지 않는다. 인증된 클라이언트와 허가된 장치의 실제 데이터 연결까지 일치시킨다.

장치 상태: 발견 → 차단 또는 사용 가능 → 예약 → 연결 중 → 사용 중 → 해제 중 → 사용 가능. 점유권은 원자적으로 획득한다. 물리 제거 시 기존 핸들을 폐기한다. 통신이 끊기면 복구 상태에서 실제 점유와 저장장치 안전을 확인한 뒤에만 재할당한다.

## 구현 순서와 합격 기준

| 단계 | 구현 범위 | 완료 판정 |
|---|---|---|
| 0. 즉시 착수 | Rust 장치 모델, Linux 읽기 전용 열거, `rapiusb device list` 및 `inspect 3-1`. sysfs와 mountinfo의 장치 번호로 하위 파티션까지 대조 | 기준선 입력에서 `0781:5567`, `3-1`, 480, 공백 포함 경로 및 차단 사유 일치. 허브·루트·판정 불가 장치 제외 또는 차단. 장치 없음과 조회 실패 구분 |
| 1. 서버 | hotplug, Linux 백엔드, 공유/해제, 점유권, systemd, 제한된 권한 분리 | 동시 요청 두 건 중 한 건만 성공. 재삽입·예약 만료·강제 종료 후 잘못된 재할당 없음. 마운트 중 bind 거부 |
| 2. 클라이언트 | 격리망 Linux 연결/해제부터 검증. Windows는 usbip-win2 후보의 서명·라이선스 확인 후 네이티브 인식 시험 | 승인된 테스트 매체의 VID:PID와 용량 일치, 읽기 전용 테스트 파일 해시 일치. 안전 제거 후 Pi 드라이버 복귀. Windows 장치 관리자 확인은 WSL과 구분 |
| 3. 관리·보안 | mDNS 검색, 상호 인증, 장치 ACL, 보호 터널, 감사 로그, 웹 대시보드와 데스크톱 UI | 미인가 사용자·직접 데이터 연결 거부. 승인된 장치만 연결. UI와 실제 소유권 일치 |
| 4. 안정화 | 반복 연결, 물리 제거, LAN 단절, 전원·온도·처리량 기록 | 100회 연결/해제, 24시간 연속 시험에서 데이터 불일치·고착 0건. USB 2.0은 로컬 대비 측정. 별도 USB 3 SSD 초기 읽기 60 MB/s, 장기 90~100 MB/s 목표 |
| 5. 조건부 자체 엔진 | 측정된 커널 제약이 있을 때만 Rust URB 제출·취소, 버퍼 관리, Isochronous 및 자체 Windows 드라이버 검토 | 동일 장치 시험에서 기존 경로 대비 개선 입증, 취소·제거 경합과 호환성 회귀 없음 |

## 첫 인도물 및 안전선

1. 기존 작업을 보존하고 이 문서가 위치한 폴더에서 0단계 실제 코딩을 시작한다. SSH가 없어도 로컬 실장치 열거와 기준선 기반 테스트를 진행한다. 실측값을 프로그램에 하드코딩하지 않는다.
2. 마운트 중, 공백 이스케이프, 제거 경합, 마운트 상태 불명에 대한 회귀 테스트를 작성한다. 포맷 검사, 관련 테스트, CLI 실행 결과와 변경 경로를 보고한다. 로컬·테스트 입력·Pi 실기 결과를 분리한다.
3. 이번 착수 범위에서는 Pi 패키지 설치, 모듈 로드, 마운트 해제, bind, 포트 개방, 매체 쓰기 금지. 실기 변경 전 별도 승인과 원복 절차가 필요하다. 자격 증명은 문서·코드·로그에 남기지 않는다.

참조: [Linux USB/IP](https://docs.kernel.org/usb/usbip_protocol.html), [usbipd 보안 제약](https://manpages.debian.org/trixie/usbip/usbipd.8.en.html), [Windows 후보](https://github.com/vadimgrn/usbip-win2), [Silex 동작 기준](https://www.silextechnology.com/sx-virtual-link-faq).
