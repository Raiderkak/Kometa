import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

type Tab = "send" | "receive" | "history";

export default function App() {
  const [tab, setTab] = useState<Tab>("send");
  const [version, setVersion] = useState("");

  useEffect(() => {
    invoke<string>("app_version")
      .then(setVersion)
      .catch(() => setVersion("dev"));
  }, []);

  return (
    <div className="shell">
      <aside className="side">
        <div className="brand">
          <span className="comet" aria-hidden />
          Kometa
        </div>
        <nav>
          <button className={tab === "send" ? "on" : ""} onClick={() => setTab("send")}>
            Отправить
          </button>
          <button className={tab === "receive" ? "on" : ""} onClick={() => setTab("receive")}>
            Получить
          </button>
          <button className={tab === "history" ? "on" : ""} onClick={() => setTab("history")}>
            История
          </button>
        </nav>
        <div className="ver">v{version}</div>
      </aside>

      <main className="main">
        {tab === "send" && (
          <section>
            <h1>Отправить файлы</h1>
            <p className="sub">Перетащите файлы или папку. Размер не важен.</p>
            <div className="drop">
              <div className="trail" aria-hidden />
              <strong>Бросьте сюда</strong>
              <span>или нажмите, чтобы выбрать</span>
            </div>
          </section>
        )}
        {tab === "receive" && (
          <section>
            <h1>Получить файлы</h1>
            <p className="sub">Вставьте тикет или ссылку kometa:// от отправителя.</p>
            <div className="row">
              <input placeholder="Тикет или ссылка" />
              <button className="primary">Подключиться</button>
            </div>
          </section>
        )}
        {tab === "history" && (
          <section>
            <h1>История</h1>
            <p className="sub">Здесь появятся завершённые передачи.</p>
          </section>
        )}
      </main>
    </div>
  );
}
