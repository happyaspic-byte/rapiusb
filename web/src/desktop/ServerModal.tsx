import { useEffect, useState } from 'react';
import type { DiscoveredServer } from '../types';

export function ServerModal({
  initialAutoScan,
  onClose,
  onDiscover,
  onAddServer,
}: {
  initialAutoScan: boolean;
  onClose: () => void;
  onDiscover: (extraPort?: number) => Promise<DiscoveredServer[]>;
  onAddServer: (params: {
    api_base_url: string;
    client_name?: string;
    pairing_code?: string;
    client_token?: string;
    expected_tls_sha256?: string;
  }) => Promise<boolean>;
}) {
  const [scanning, setScanning] = useState(false);
  const [found, setFound] = useState<DiscoveredServer[]>([]);
  const [customPort, setCustomPort] = useState('');
  const [url, setUrl] = useState('');
  const [clientName, setClientName] = useState('');
  const [pairingCode, setPairingCode] = useState('');
  const [expectedSha, setExpectedSha] = useState('');
  const [submitting, setSubmitting] = useState(false);

  const runScan = async () => {
    setScanning(true);
    const portNum = customPort.trim() ? Number(customPort.trim()) : undefined;
    const list = await onDiscover(Number.isFinite(portNum) ? portNum : undefined);
    setFound(list);
    if (list.length > 0 && !url) {
      setUrl(list[0].api_base_url);
      setExpectedSha(list[0].tls_cert_sha256);
    }
    setScanning(false);
  };

  useEffect(() => {
    if (initialAutoScan) {
      void runScan();
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!url.trim()) return;
    setSubmitting(true);
    const ok = await onAddServer({
      api_base_url: url.trim(),
      client_name: clientName.trim() || undefined,
      pairing_code: pairingCode.trim() || undefined,
      expected_tls_sha256: expectedSha.trim() || undefined,
    });
    setSubmitting(false);
    if (ok) onClose();
  };

  return (
    <div
      className="overlay overlay-center"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="modal-box" role="dialog" aria-modal="true" aria-labelledby="srv-modal-title">
        <div className="section-header">
          <h2 id="srv-modal-title" className="section-title">
            RapiUSB 서버 검색 및 등록
          </h2>
          <button type="button" className="btn" onClick={onClose}>
            닫기
          </button>
        </div>

        <section className="card">
          <div className="section-header">
            <strong>네트워크 자동 검색</strong>
            <div className="toolbar">
              <input
                className="input"
                type="number"
                aria-label="검색 UDP 포트 (선택)"
                placeholder="포트 (기본 8422)"
                style={{ width: '140px' }}
                value={customPort}
                onChange={(e) => setCustomPort(e.target.value)}
              />
              <button
                type="button"
                className="btn btn-primary"
                disabled={scanning}
                onClick={() => void runScan()}
              >
                {scanning ? '검색 중...' : '다시 검색'}
              </button>
            </div>
          </div>

          {found.length === 0 ? (
            <div className="device-card-meta">
              {scanning
                ? '같은 네트워크의 RapiUSB 서버를 찾는 중입니다...'
                : '발견된 서버가 없거나 아래에서 주소를 직접 입력할 수 있습니다.'}
            </div>
          ) : (
            <div style={{ display: 'grid', gap: '0.5rem' }}>
              {found.map((s) => (
                <div
                  key={s.server_id}
                  className="device-card"
                  style={{ padding: '0.65rem 0.85rem' }}
                >
                  <div>
                    <strong>{s.server_name}</strong>{' '}
                    <span className="mono device-card-meta">({s.api_base_url})</span>
                    <div className="mono device-card-meta">
                      TLS 지문: {s.tls_cert_sha256.slice(0, 16)}…
                    </div>
                  </div>
                  <button
                    type="button"
                    className="btn btn-primary"
                    onClick={() => {
                      setUrl(s.api_base_url);
                      setExpectedSha(s.tls_cert_sha256);
                    }}
                  >
                    선택
                  </button>
                </div>
              ))}
            </div>
          )}
        </section>

        <form onSubmit={handleSubmit} style={{ display: 'grid', gap: '0.75rem' }}>
          <div className="form-field">
            <label htmlFor="server-url-input">서버 주소 (IP 또는 URL)</label>
            <input
              id="server-url-input"
              className="input"
              type="url"
              required
              placeholder="http://rapi.local:8420 또는 http://127.0.0.1:8420"
              value={url}
              onChange={(e) => setUrl(e.target.value)}
            />
          </div>

          <div className="form-field">
            <label htmlFor="pairing-code-input">
              페어링 코드 (비워두면 관리자 승인 대기 상태로 등록)
            </label>
            <input
              id="pairing-code-input"
              className="input"
              type="password"
              placeholder="서버 pairing.code 입력"
              value={pairingCode}
              onChange={(e) => setPairingCode(e.target.value)}
            />
          </div>

          <div className="form-field">
            <label htmlFor="client-pc-name-input">이 PC 표시 이름 (선택)</label>
            <input
              id="client-pc-name-input"
              className="input"
              type="text"
              placeholder="예: My-Desktop-PC"
              value={clientName}
              onChange={(e) => setClientName(e.target.value)}
            />
          </div>

          <button type="submit" className="btn btn-primary" disabled={submitting}>
            {submitting ? '서버 등록 및 인증 중...' : '서버 등록'}
          </button>
        </form>
      </div>
    </div>
  );
}
