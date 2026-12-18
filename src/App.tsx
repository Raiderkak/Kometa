import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import QRCode from "qrcode";
import { Key, Lang, tr } from "./i18n";

type Tab = "send" | "receive" | "transfers" | "settings";
type Status = "running" | "paused" | "done" | "failed" | "cancelled";

type AppInfo = { version: string; device: string; shell: boolean; download_dir: string };
type Share = { id: string; link: string; name: string; files: number; total: number; created: number };
type Offer = {
  id: string;
  sender_name: string;
  sender_id: string;
  root: string;
  files: number;
  total: number;
  trusted: boolean;
  preview: string[];
  dest_default: string;
  free: number | null;
};
type TView = {
  id: string;
  name: string;
  sender_name: string;
  status: Status;
  total: number;
  done_bytes: number;
  files: number;
  files_done: number;
  speed: number;
  eta: number | null;
  error: string | null;
  dest: string;
  started: number;
  current: string;
};
type Trusted = { id: string; name: string };

function fmtBytes(n: number) {
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) {
    n /= 1024;
    i++;
  }
  return `${n.toFixed(i === 0 ? 0 : 1)} ${u[i]}`;
}

function fmtEta(s: number) {
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  if (h > 0) return `${h}:${String(m).padStart(2, "0")}:${String(sec).padStart(2, "0")}`;
  return `${m}:${String(sec).padStart(2, "0")}`;
}

function QrBox({ text }: { text: string }) {
  const [src, setSrc] = useState("");
  useEffect(() => {
    QRCode.toDataURL(text, { margin: 1, width: 260, errorCorrectionLevel: "L" })
      .then(setSrc)
      .catch(() => setSrc(""));
  }, [text]);
  return src ? <img className="qr" src={src} alt="QR" /> : null;
}

export default function App() {
  const [lang, setLang] = useState<Lang>(() => (localStorage.getItem("lang") as Lang) || "ru");
  const [theme, setTheme] = useState<string>(() => localStorage.getItem("theme") || "system");
  const t = useCallback((k: Key) => tr(lang, k), [lang]);

  const [tab, setTab] = useState<Tab>("send");
  const [info, setInfo] = useState<AppInfo | null>(null);

  // отправка
  const [shares, setShares] = useState<Share[]>([]);
  const [hashing, setHashing] = useState<{ done: number; total: number; bytes_done: number; bytes_total: number } | null>(null);
  const [sendErr, setSendErr] = useState("");
  const [copiedId, setCopiedId] = useState("");
  const [qrId, setQrId] = useState("");

  // получение
  const [link, setLink] = useState("");
  const [checking, setChecking] = useState(false);
  const [recvErr, setRecvErr] = useState("");
  const [offer, setOffer] = useState<Offer | null>(null);
  const [destDir, setDestDir] = useState("");
  const [trust, setTrust] = useState(false);
  const [clip, setClip] = useState("");
  const [elapsed, setElapsed] = useState(0);
  const reqToken = useRef(0);
  const [askFolder, setAskFolder] = useState(() => localStorage.getItem("askFolder") !== "0");
  const seenClip = useRef("");

  // передачи
  const [transfers, setTransfers] = useState<TView[]>([]);
  const [trusted, setTrusted] = useState<Trusted[]>([]);
  const [limit, setLimit] = useState(0);
  const [hashThreads, setHashThreads] = useState(4);

  useEffect(() => {
    localStorage.setItem("askFolder", askFolder ? "1" : "0");
  }, [askFolder]);

  // секундомер ожидания соединения
  useEffect(() => {
    if (!checking) {
      setElapsed(0);
      return;
    }
    const t0 = Date.now();
    const id = window.setInterval(() => setElapsed(Math.floor((Date.now() - t0) / 1000)), 500);
    return () => window.clearInterval(id);
  }, [checking]);

  // тема и язык
  useEffect(() => {
    localStorage.setItem("lang", lang);
    document.documentElement.lang = lang;
  }, [lang]);
  useEffect(() => {
    localStorage.setItem("theme", theme);
    if (theme === "system") document.documentElement.removeAttribute("data-theme");
    else document.documentElement.setAttribute("data-theme", theme);
  }, [theme]);

  const reloadTransfers = useCallback(() => {
    invoke<TView[]>("list_transfers").then(setTransfers).catch(() => {});
  }, []);
  const reloadTrusted = useCallback(() => {
    invoke<Trusted[]>("list_trusted").then(setTrusted).catch(() => {});
  }, []);

  useEffect(() => {
    invoke<AppInfo>("app_info").then(setInfo).catch(() => {});
    invoke<Share[]>("list_shares").then(setShares).catch(() => {});
    invoke<{ speed_limit: number; hash_threads: number }>("get_settings")
      .then((x) => {
        setLimit(x.speed_limit);
        setHashThreads(x.hash_threads);
      })
      .catch(() => {});
    reloadTransfers();
    reloadTrusted();
  }, [reloadTransfers, reloadTrusted]);

  // ---------- отправка ----------
  const sendPaths = useCallback(async (paths: string[]) => {
    if (paths.length === 0) return;
    setTab("send");
    setSendErr("");
    setHashing({ done: 0, total: 1, bytes_done: 0, bytes_total: 0 });
    try {
      const s = await invoke<Share>("prepare_send", { paths });
      setShares((x) => [s, ...x]);
    } catch (e) {
      setSendErr(String(e));
    } finally {
      setHashing(null);
    }
  }, []);

  // ---------- получение ----------
  const checkLink = useCallback(
    async (raw: string, autoAccept = true) => {
      const l = raw.trim();
      if (!l) return;
      setTab("receive");
      setLink(l);
      const token = ++reqToken.current;
      setChecking(true);
      setRecvErr("");
      setOffer(null);
      try {
        const o = await invoke<Offer>("fetch_offer", { link: l });
        if (token !== reqToken.current) return; // пользователь отменил
        if (o.trusted && autoAccept) {
          await invoke("accept_offer", { id: o.id, destDir: null, trust: false });
          setLink("");
          setTab("transfers");
          reloadTransfers();
        } else {
          setOffer(o);
          setDestDir(o.dest_default);
          setTrust(false);
        }
      } catch (e) {
        if (token === reqToken.current) setRecvErr(String(e));
      } finally {
        if (token === reqToken.current) setChecking(false);
      }
    },
    [reloadTransfers]
  );

  async function acceptOffer() {
    if (!offer) return;
    let dir = destDir;
    if (askFolder) {
      const p = await open({ directory: true, multiple: false, defaultPath: destDir, title: t("chooseFolder") });
      if (typeof p !== "string") return; // отказался выбирать папку
      dir = p;
      setDestDir(p);
    }
    try {
      await invoke("accept_offer", { id: offer.id, destDir: dir, trust });
      setOffer(null);
      setLink("");
      reloadTrusted();
      reloadTransfers();
      setTab("transfers");
    } catch (e) {
      setRecvErr(String(e));
    }
  }

  async function declineOffer() {
    if (offer) await invoke("decline_offer", { id: offer.id });
    setOffer(null);
  }

  async function pickDest() {
    const p = await open({ directory: true, multiple: false });
    if (typeof p === "string") setDestDir(p);
  }

  // ---------- события ----------
  const sendRef = useRef(sendPaths);
  const checkRef = useRef(checkLink);
  sendRef.current = sendPaths;
  checkRef.current = checkLink;

  // обработка путей/ссылок, пришедших из проводника, второго запуска и т.п.
  const handleIncoming = useCallback((args: string[]) => {
    const links = args.filter((a) => a.startsWith("kometa://"));
    const paths = args.filter((a) => !a.startsWith("kometa://"));
    if (links.length > 0) checkRef.current(links[0]);
    if (paths.length > 0) sendRef.current(paths);
  }, []);

  useEffect(() => {
    const unsubs: Array<() => void> = [];
    let batch: string[] = [];
    let timer: number | undefined;
    const push = (args: string[]) => {
      batch = batch.concat(args);
      window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        const b = batch;
        batch = [];
        handleIncoming(b);
      }, 700);
    };

    invoke<string[]>("startup_paths").then((a) => a.length && push(a)).catch(() => {});
    listen<string[]>("open-paths", (e) => push(e.payload)).then((u) => unsubs.push(u));
    listen<TView>("transfer-update", (e) => {
      setTransfers((list) => {
        const i = list.findIndex((x) => x.id === e.payload.id);
        if (i === -1) return [e.payload, ...list];
        const copy = list.slice();
        copy[i] = e.payload;
        return copy;
      });
    }).then((u) => unsubs.push(u));
    listen<{ done: number; total: number; bytes_done: number; bytes_total: number }>("hash-progress", (e) =>
      setHashing(e.payload.done >= e.payload.total ? null : e.payload)
    ).then((u) => unsubs.push(u));
    getCurrentWebview()
      .onDragDropEvent((ev) => {
        if (ev.payload.type === "drop" && ev.payload.paths.length > 0) {
          sendRef.current(ev.payload.paths);
        }
      })
      .then((u) => unsubs.push(u))
      .catch(() => {});

    return () => {
      window.clearTimeout(timer);
      unsubs.forEach((u) => u());
    };
  }, [handleIncoming]);

  // ссылка в буфере обмена
  useEffect(() => {
    const check = async () => {
      try {
        const txt = (await navigator.clipboard.readText()).trim();
        if (txt.startsWith("kometa://") && txt !== seenClip.current) {
          seenClip.current = txt;
          setClip(txt);
        }
      } catch {
        /* нет доступа к буферу, это нормально */
      }
    };
    window.addEventListener("focus", check);
    check();
    return () => window.removeEventListener("focus", check);
  }, []);

  // ---------- действия ----------
  async function pickFiles() {
    const p = await open({ multiple: true, directory: false });
    if (Array.isArray(p)) sendPaths(p);
    else if (typeof p === "string") sendPaths([p]);
  }
  async function pickFolder() {
    const p = await open({ multiple: false, directory: true });
    if (typeof p === "string") sendPaths([p]);
  }
  async function copy(s: Share) {
    await navigator.clipboard.writeText(s.link);
    setCopiedId(s.id);
    setTimeout(() => setCopiedId(""), 1500);
  }
  async function stopShare(id: string) {
    await invoke("stop_share", { id });
    setShares((x) => x.filter((s) => s.id !== id));
  }
  async function toggleShell() {
    if (!info) return;
    try {
      const on = await invoke<boolean>("shell_integration", { enable: !info.shell });
      setInfo({ ...info, shell: on });
    } catch (e) {
      alert(String(e));
    }
  }
  async function changeLimit(mb: number) {
    const bps = mb * 1024 * 1024;
    setLimit(bps);
    await invoke("set_speed_limit", { bytesPerSec: bps });
  }
  async function changeHashThreads(n: number) {
    setHashThreads(n);
    await invoke("set_hash_threads", { n });
  }
  async function removeTrusted(id: string) {
    await invoke("remove_trusted", { id });
    reloadTrusted();
  }

  const active = transfers.filter((x) => x.status === "running" || x.status === "paused");
  const needSpace = offer && offer.free !== null && offer.total > offer.free;
  const stLabel = (s: Status) => t(("st_" + s) as Key);

  return (
    <div className="shell">
      <aside className="side">
        <div className="brand">
          <span className="comet" aria-hidden />
          Kometa
        </div>
        <nav>
          {(["send", "receive", "transfers", "settings"] as Tab[]).map((k) => (
            <button key={k} className={tab === k ? "on" : ""} onClick={() => setTab(k)}>
              {t(k)}
              {k === "transfers" && active.length > 0 && <span className="badge">{active.length}</span>}
            </button>
          ))}
        </nav>
        <div className="ver">
          {info?.device} · v{info?.version}
        </div>
      </aside>

      <main className="main">
        {clip && tab !== "receive" && (
          <div className="banner">
            <span>{t("clipFound")}</span>
            <button
              className="primary small"
              onClick={() => {
                const c = clip;
                setClip("");
                checkLink(c);
              }}
            >
              {t("clipOpen")}
            </button>
            <button className="ghost small" onClick={() => setClip("")}>
              ✕
            </button>
          </div>
        )}

        {/* ===== ОТПРАВИТЬ ===== */}
        {tab === "send" && (
          <section>
            <h1>{t("sendTitle")}</h1>
            <p className="sub">{t("sendSub")}</p>

            {hashing ? (
              <div className="drop busy">
                <strong>{t("hashing")}</strong>
                <span>
                  {t("hashingSub")} · {hashing.done}/{hashing.total}
                  {hashing.bytes_total > 0 && (
                    <>
                      {" "}
                      · {fmtBytes(hashing.bytes_done)} / {fmtBytes(hashing.bytes_total)}
                    </>
                  )}
                </span>
                <div className="bar wide">
                  {hashing.bytes_total > 0 ? (
                    <i style={{ width: `${(hashing.bytes_done / hashing.bytes_total) * 100}%` }} />
                  ) : (
                    <i className="indet" />
                  )}
                </div>
              </div>
            ) : (
              <div className="drop" onClick={pickFiles} role="button" tabIndex={0}>
                <div className="trail" aria-hidden />
                <strong>{t("dropHere")}</strong>
                <span>{t("dropSub")}</span>
                <div className="row center" onClick={(e) => e.stopPropagation()}>
                  <button className="ghost" onClick={pickFiles}>
                    {t("pickFiles")}
                  </button>
                  <button className="ghost" onClick={pickFolder}>
                    {t("pickFolder")}
                  </button>
                </div>
              </div>
            )}
            {sendErr && <p className="err">{sendErr}</p>}

            {shares.map((s) => (
              <div className="card" key={s.id}>
                <div className="name">{s.name}</div>
                <div className="meta">
                  {s.files} {t("files")} · {fmtBytes(s.total)} · {t("sentOn")}{" "}
                  {new Date(s.created * 1000).toLocaleString(lang)} · {t("keepOpen")}
                </div>
                <div className="linkbox">{s.link}</div>
                <div className="row">
                  <button className="primary" onClick={() => copy(s)}>
                    {copiedId === s.id ? t("copied") : t("copyLink")}
                  </button>
                  <button className="ghost" onClick={() => setQrId(qrId === s.id ? "" : s.id)}>
                    {qrId === s.id ? t("hideQr") : t("showQr")}
                  </button>
                  <button className="ghost" onClick={() => stopShare(s.id)}>
                    {t("stopShare")}
                  </button>
                </div>
                {qrId === s.id && <QrBox text={s.link} />}
              </div>
            ))}
          </section>
        )}

        {/* ===== ПОЛУЧИТЬ ===== */}
        {tab === "receive" && (
          <section>
            <h1>{t("receiveTitle")}</h1>
            <p className="sub">{t("receiveSub")}</p>
            <div className="row">
              <input
                placeholder={t("linkPlaceholder")}
                value={link}
                onChange={(e) => setLink(e.target.value)}
                disabled={checking}
              />
              <button className="primary" onClick={() => checkLink(link, false)} disabled={checking || !link.trim()}>
                {checking ? t("checking") : t("check")}
              </button>
            </div>
            {checking && (
              <div className="card">
                <div className="name">
                  {t("connectingSender")} {elapsed} {t("sec")}
                </div>
                <div className="bar">
                  <i className="indet" />
                </div>
                {elapsed >= 12 && <div className="meta">{t("connectingHint")}</div>}
                <div className="row">
                  <button
                    className="ghost"
                    onClick={() => {
                      reqToken.current++;
                      setChecking(false);
                    }}
                  >
                    {t("cancel")}
                  </button>
                </div>
              </div>
            )}
            {recvErr && <p className="err">{recvErr}</p>}

            {offer && (
              <div className="card">
                <div className="meta">
                  {t("offerFrom")} <b>{offer.sender_name}</b>
                  {offer.trusted && <span className="pill">{t("trustedBadge")}</span>}
                </div>
                <div className="name">{offer.root}</div>
                <div className="meta">
                  {offer.files} {t("files")} · {fmtBytes(offer.total)}
                </div>
                <ul className="preview">
                  {offer.preview.map((p) => (
                    <li key={p}>{p}</li>
                  ))}
                  {offer.files > offer.preview.length && (
                    <li className="muted">
                      {t("andMore")} {offer.files - offer.preview.length}…
                    </li>
                  )}
                </ul>
                <div className="meta">
                  {t("saveTo")}: <b>{destDir}</b>{" "}
                  <button className="link" onClick={pickDest}>
                    {t("change")}
                  </button>
                </div>
                {offer.free !== null && (
                  <div className={needSpace ? "err" : "meta"}>
                    {needSpace ? t("notEnough") + ": " : t("freeSpace") + ": "}
                    {fmtBytes(offer.free)}
                  </div>
                )}
                <label className="check">
                  <input type="checkbox" checked={trust} onChange={(e) => setTrust(e.target.checked)} />
                  {t("trustCheck")}
                </label>
                <div className="row">
                  <button className="primary" onClick={acceptOffer}>
                    {t("accept")}
                  </button>
                  <button className="ghost" onClick={declineOffer}>
                    {t("decline")}
                  </button>
                </div>
              </div>
            )}
          </section>
        )}

        {/* ===== ПЕРЕДАЧИ ===== */}
        {tab === "transfers" && (
          <section>
            <div className="head">
              <h1>{t("transfers")}</h1>
              {transfers.some((x) => !["running", "paused"].includes(x.status)) && (
                <button
                  className="ghost"
                  onClick={async () => {
                    await invoke("clear_finished");
                    reloadTransfers();
                  }}
                >
                  {t("clearFinished")}
                </button>
              )}
            </div>
            {transfers.length === 0 && <p className="sub">{t("noTransfers")}</p>}
            {transfers.map((x) => {
              const pct = x.total > 0 ? Math.min(100, (x.done_bytes / x.total) * 100) : 0;
              return (
                <div className={`card st-${x.status}`} key={x.id}>
                  <div className="line">
                    <div className="name">{x.name}</div>
                    <span className={`pill ${x.status}`}>{stLabel(x.status)}</span>
                  </div>
                  <div className="meta">
                    {t("from")} <b>{x.sender_name}</b> · {x.files_done}/{x.files} {t("files")}
                  </div>
                  {x.status === "running" && x.current && (
                    <div className="meta cur">
                      {t("currentFile")}: {x.current}
                    </div>
                  )}
                  {x.status === "running" && x.done_bytes === 0 && x.speed === 0 && (
                    <div className="meta">{t("connectingSender")}</div>
                  )}
                  <div className="bar">
                    <i style={{ width: `${x.status === "done" ? 100 : pct}%` }} />
                  </div>
                  <div className="meta">
                    {fmtBytes(x.done_bytes)} / {fmtBytes(x.total)} · {pct.toFixed(1)}%
                    {x.status === "running" && x.speed > 0 && <> · {fmtBytes(x.speed)}/s</>}
                    {x.eta !== null && (
                      <>
                        {" "}
                        · {fmtEta(x.eta)} {t("left")}
                      </>
                    )}
                  </div>
                  {x.error && <div className="err">{x.error}</div>}
                  <div className="row">
                    {x.status === "running" && (
                      <button className="ghost" onClick={() => invoke("pause_transfer", { id: x.id })}>
                        {t("pause")}
                      </button>
                    )}
                    {(x.status === "paused" || x.status === "failed") && (
                      <button className="primary" onClick={() => invoke("resume_transfer", { id: x.id })}>
                        {t("resume")}
                      </button>
                    )}
                    {(x.status === "running" || x.status === "paused" || x.status === "failed") && (
                      <button className="ghost" onClick={() => invoke("cancel_transfer", { id: x.id })}>
                        {t("cancel")}
                      </button>
                    )}
                    {x.status === "done" && (
                      <button className="ghost" onClick={() => invoke("reveal_path", { path: x.dest })}>
                        {t("open")}
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
          </section>
        )}

        {/* ===== НАСТРОЙКИ ===== */}
        {tab === "settings" && (
          <section>
            <h1>{t("settings")}</h1>
            <div className="card">
              <div className="line">
                <span>{t("language")}</span>
                <div className="seg">
                  {(["ru", "en"] as Lang[]).map((l) => (
                    <button key={l} className={lang === l ? "on" : ""} onClick={() => setLang(l)}>
                      {l === "ru" ? "Русский" : "English"}
                    </button>
                  ))}
                </div>
              </div>
              <div className="line">
                <span>{t("theme")}</span>
                <div className="seg">
                  {[
                    ["system", "themeSystem"],
                    ["dark", "themeDark"],
                    ["light", "themeLight"],
                  ].map(([v, k]) => (
                    <button key={v} className={theme === v ? "on" : ""} onClick={() => setTheme(v)}>
                      {t(k as Key)}
                    </button>
                  ))}
                </div>
              </div>
            </div>

            <div className="card">
              <div className="name">{t("askFolder")}</div>
              <div className="meta">{t("askFolderSub")}</div>
              <div className="seg">
                <button className={askFolder ? "on" : ""} onClick={() => setAskFolder(true)}>
                  {t("on")}
                </button>
                <button className={!askFolder ? "on" : ""} onClick={() => setAskFolder(false)}>
                  {t("off")}
                </button>
              </div>
            </div>

            <div className="card">
              <div className="name">{t("hashThreads")}</div>
              <div className="meta">{t("hashThreadsSub")}</div>
              <div className="seg">
                {[1, 2, 4, 8].map((n) => (
                  <button key={n} className={hashThreads === n ? "on" : ""} onClick={() => changeHashThreads(n)}>
                    {n}
                  </button>
                ))}
              </div>
            </div>

            <div className="card">
              <div className="name">{t("speedLimit")}</div>
              <div className="meta">{t("speedLimitSub")}</div>
              <div className="seg">
                {[0, 1, 5, 10, 50, 100].map((mb) => (
                  <button
                    key={mb}
                    className={limit === mb * 1024 * 1024 ? "on" : ""}
                    onClick={() => changeLimit(mb)}
                  >
                    {mb === 0 ? t("unlimited") : `${mb} MB/s`}
                  </button>
                ))}
              </div>
            </div>

            <div className="card">
              <div className="name">{t("windowsInt")}</div>
              <div className="meta">{t("windowsIntSub")}</div>
              <div className="row">
                <button className={info?.shell ? "ghost" : "primary"} onClick={toggleShell}>
                  {info?.shell ? t("off") : t("on")}
                </button>
              </div>
            </div>

            <div className="card">
              <div className="name">{t("trusted")}</div>
              {trusted.length === 0 && <div className="meta">{t("noTrusted")}</div>}
              {trusted.map((d) => (
                <div className="line" key={d.id}>
                  <span>{d.name}</span>
                  <button className="ghost small" onClick={() => removeTrusted(d.id)}>
                    {t("remove")}
                  </button>
                </div>
              ))}
            </div>
          </section>
        )}
      </main>
    </div>
  );
}
