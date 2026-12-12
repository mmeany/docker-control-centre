// Settings: the Docker engine (Automatic or an address, applied straight
// away), the layout (Explorer or dashboard), where `docker compose` runs
// (inside WSL, which a WSL engine needs for bind mounts, or on this machine;
// only Windows offers WSL) and which WSL distro.
import { useEffect, useState } from "react";
import { appApi, type AboutInfo } from "../api/app";
import { engineApi, ENGINE_ADDRESS_KEY, type EngineSelection, type EngineTest } from "../api/engine";
import { describeSelection, describeSource, looksLikeDockerDesktop, readAddress } from "./engineChoice";
import type { AppError, Settings } from "../api/core";
import { composeApi, COMPOSE_DISTRO_KEY, COMPOSE_MODE_KEY, type ComposeOutput, type Distro } from "../api/compose";
import { LAYOUT_KEY, LAYOUTS, readLayout, type Layout } from "../shell/layout";
import { DialogHelp } from "../components/HelpDialog";
import { anyColumnLayouts, resetAllColumnLayouts } from "../state/columns";

interface Props {
  settings: Settings;
  onSaved: (s: Settings) => void;
  onClose: () => void;
}

export function SettingsDialog({ settings, onSaved, onClose }: Props) {
  const savedAddress = readAddress(settings.values[ENGINE_ADDRESS_KEY]);
  const [automatic, setAutomatic] = useState(savedAddress === null);
  const [address, setAddress] = useState(savedAddress ?? "");
  const [selection, setSelection] = useState<EngineSelection | null>(null);
  const [engineTest, setEngineTest] = useState<{ busy: boolean; out: EngineTest | null; error: string | null }>({ busy: false, out: null, error: null });
  const [os, setOs] = useState<AboutInfo["os"] | null>(null);
  const [layout, setLayout] = useState<Layout>(readLayout(settings.values[LAYOUT_KEY]));
  const savedMode = settings.values[COMPOSE_MODE_KEY];
  // Unsaved: WSL on Windows, this computer elsewhere (as Rust decides).
  const [modeChoice, setMode] = useState<"wsl" | "host" | null>(savedMode === "host" || savedMode === "wsl" ? savedMode : null);
  const windows = os === "windows";
  const mode: "wsl" | "host" = modeChoice ?? (windows || os === null ? "wsl" : "host");
  const [distro, setDistro] = useState(typeof settings.values[COMPOSE_DISTRO_KEY] === "string" ? (settings.values[COMPOSE_DISTRO_KEY] as string) : "");
  const [distros, setDistros] = useState<Distro[] | null>(null);
  const [test, setTest] = useState<{ busy: boolean; out: ComposeOutput | null; error: string | null }>({ busy: false, out: null, error: null });
  const [saving, setSaving] = useState(false);
  // Reset all column layouts: asks in place, then says when it's done.
  const [columnsReset, setColumnsReset] = useState<"idle" | "asking" | "done">("idle");
  const hasColumnLayouts = anyColumnLayouts(settings.values);

  async function resetColumns() {
    try {
      const s = await resetAllColumnLayouts(settings.values);
      if (s) onSaved(s);
      setColumnsReset("done");
    } catch (e) {
      setColumnsReset("idle");
      setTest({ busy: false, out: null, error: (e as AppError).message });
    }
  }

  useEffect(() => {
    let stale = false;
    composeApi
      .distros()
      .then((d) => !stale && setDistros(d))
      .catch(() => !stale && setDistros([]));
    engineApi
      .selection()
      .then((s) => !stale && setSelection(s))
      .catch(() => {});
    appApi
      .aboutInfo()
      .then((a) => !stale && setOs(a.os))
      .catch(() => !stale && setOs("windows"));
    return () => {
      stale = true;
    };
  }, []);

  /** The address chosen in the dialog; null = Automatic. */
  const chosen = automatic ? null : readAddress(address);

  async function saveEngine(): Promise<boolean> {
    if (!automatic && chosen === null) {
      setEngineTest({ busy: false, out: null, error: "Type an address, or choose Automatic." });
      return false;
    }
    if (chosen === savedAddress && selection) return true;
    try {
      setSelection(await engineApi.setAddress(chosen));
      return true;
    } catch (e) {
      setEngineTest({ busy: false, out: null, error: (e as AppError).message });
      return false;
    }
  }

  async function testEngine() {
    if (!automatic && chosen === null) {
      setEngineTest({ busy: false, out: null, error: "Type an address, or choose Automatic." });
      return;
    }
    setEngineTest({ busy: true, out: null, error: null });
    try {
      setEngineTest({ busy: false, out: await engineApi.testAddress(chosen), error: null });
    } catch (e) {
      setEngineTest({ busy: false, out: null, error: (e as AppError).message });
    }
  }

  async function save(): Promise<boolean> {
    setSaving(true);
    try {
      if (!(await saveEngine())) return false;
      await appApi.setValue(LAYOUT_KEY, layout);
      await appApi.setValue(COMPOSE_MODE_KEY, mode);
      onSaved(await appApi.setValue(COMPOSE_DISTRO_KEY, distro || null));
      return true;
    } catch (e) {
      setTest({ busy: false, out: null, error: (e as AppError).message });
      return false;
    } finally {
      setSaving(false);
    }
  }

  async function runTest() {
    if (!(await save())) return;
    setTest({ busy: true, out: null, error: null });
    try {
      setTest({ busy: false, out: await composeApi.version(), error: null });
    } catch (e) {
      setTest({ busy: false, out: null, error: (e as AppError).message });
    }
  }

  const def = distros?.find((d) => d.default);
  const ok = test.out?.code === 0;
  // The engine compose would meet: the typed address, else the one in use.
  const engineEndpoint = chosen ?? (automatic ? selection?.endpoint : null) ?? "";

  return (
    <div className="modal-backdrop" onMouseDown={onClose}>
      <div className="dialog dialog-wide" role="dialog" aria-modal aria-labelledby="settings-title" onMouseDown={(e) => e.stopPropagation()} onKeyDown={(e) => e.key === "Escape" && onClose()}>
        <div className="dialog-title" id="settings-title">
          Settings
          <DialogHelp topic="settings" />
        </div>
        <div className="dialog-body">
          <fieldset className="radio-group">
            <legend>Docker engine</legend>
            <label className="check-row">
              <input type="radio" name="engine" checked={automatic} onChange={() => setAutomatic(true)} /> Automatic: DOCKER_HOST, the current docker context, or the first engine found on this computer
            </label>
            {automatic && selection?.automatic && <p className="hint settings-indent">Now using {describeSelection(selection)}</p>}
            {automatic && selection?.automatic && selection.notes.map((n) => (
              <p key={n} className="hint settings-indent">
                {n}
              </p>
            ))}
            <label className="check-row">
              <input type="radio" name="engine" checked={!automatic} onChange={() => setAutomatic(false)} /> This address (tcp://, npipe:// or unix://)
            </label>
            {!automatic && (
              <input
                className="text-input mono settings-indent settings-address"
                aria-label="Engine address"
                value={address}
                placeholder={selection?.endpoint ?? "unix:///var/run/docker.sock"}
                spellCheck={false}
                autoFocus
                onChange={(e) => setAddress(e.target.value)}
              />
            )}
          </fieldset>
          <div className="settings-test">
            <button className="btn" onClick={() => void testEngine()} disabled={engineTest.busy}>
              {engineTest.busy ? "Testing…" : "Test engine"}
            </button>
            <span className="hint">Connects without saving. Saving switches engine straight away.</span>
          </div>
          {engineTest.error && <p className="warn-note">{engineTest.error}</p>}
          {engineTest.out && (
            <p className={engineTest.out.error ? "warn-note" : "ok-note"}>
              {engineTest.out.error
                ? engineTest.out.error
                : `Docker ${engineTest.out.version} answered at ${engineTest.out.selection.endpoint}${engineTest.out.selection.automatic ? `, ${describeSource(engineTest.out.selection)}` : ""}.`}
            </p>
          )}
          <fieldset className="radio-group">
            <legend>Layout</legend>
            {LAYOUTS.map((l) => (
              <label key={l.id} className="check-row">
                <input type="radio" name="layout" checked={layout === l.id} onChange={() => setLayout(l.id)} /> {l.label}: {l.title.charAt(0).toLowerCase() + l.title.slice(1)}
              </label>
            ))}
          </fieldset>
          <fieldset className="radio-group">
            <legend>Run docker compose</legend>
            {windows || mode === "wsl" ? (
              <>
                <label className="check-row">
                  <input type="radio" name="mode" checked={mode === "wsl"} onChange={() => setMode("wsl")} /> Inside WSL (for Docker Engine running in WSL: bind mounts resolve on the Linux side)
                </label>
                <label className="check-row">
                  <input type="radio" name="mode" checked={mode === "host"} onChange={() => setMode("host")} /> On this computer (Docker Desktop), using the engine above
                </label>
              </>
            ) : (
              <p className="hint">On this computer, using the engine above.</p>
            )}
          </fieldset>
          {mode === "wsl" && looksLikeDockerDesktop(engineEndpoint) && (
            <p className="warn-note">The engine is Docker Desktop's ({engineEndpoint}). Compose inside WSL talks to WSL's own engine; Docker Desktop usually wants On this computer.</p>
          )}
          {mode === "wsl" && (
            <div className="form-grid settings-grid">
              <label className="form-label" htmlFor="distro">
                WSL distro
              </label>
              <select id="distro" className="select" value={distro} onChange={(e) => setDistro(e.target.value)} disabled={distros === null}>
                <option value="">Default{def ? ` (${def.name})` : ""}</option>
                {(distros ?? []).map((d) => (
                  <option key={d.name} value={d.name}>
                    {d.name}
                    {d.running ? "" : " (stopped)"}
                    {d.version === 1 ? " (WSL 1)" : ""}
                  </option>
                ))}
              </select>
              {distros !== null && distros.length === 0 && <p className="warn-note">No WSL distros found. Install one, or run compose on this computer.</p>}
            </div>
          )}
          <div className="settings-test">
            <button className="btn" onClick={() => void runTest()} disabled={test.busy}>
              {test.busy ? "Testing…" : "Test compose"}
            </button>
            <span className="hint">Saves, then runs docker compose version the way projects will run.</span>
          </div>
          {test.error && <p className="warn-note">{test.error}</p>}
          {test.out && (
            <pre className={ok ? "ok-note" : "warn-note"}>{(test.out.stdout + test.out.stderr).trim() || `Exit code ${test.out.code}`}</pre>
          )}
          <fieldset className="radio-group">
            <legend>Columns</legend>
            {columnsReset === "asking" ? (
              <div className="warn-note settings-columns">
                <span>Every list and table goes back to its default column widths, and hidden columns show again. This can't be undone.</span>
                <button className="btn danger" onClick={() => void resetColumns()}>
                  Reset
                </button>
                <button className="btn" onClick={() => setColumnsReset("idle")}>
                  Keep
                </button>
              </div>
            ) : (
              <div className="settings-test">
                <button className="btn" onClick={() => setColumnsReset("asking")} disabled={columnsReset === "done" || !hasColumnLayouts}>
                  Reset all column layouts…
                </button>
                <span className="hint">
                  {columnsReset === "done"
                    ? "Every list and table is back to its default columns."
                    : hasColumnLayouts
                      ? "Column widths and hidden columns in every list and table."
                      : "No list or table has changed columns."}
                </span>
              </div>
            )}
          </fieldset>
        </div>
        <div className="dialog-buttons">
          <div className="spacer" />
          <button
            className="btn primary"
            disabled={saving}
            onClick={async () => {
              if (await save()) onClose();
            }}
          >
            Save
          </button>
          <button className="btn" onClick={onClose}>
            Cancel
          </button>
        </div>
      </div>
    </div>
  );
}
