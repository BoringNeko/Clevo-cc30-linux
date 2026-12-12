import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import Alert from "@mui/material/Alert";
import Box from "@mui/material/Box";
import CssBaseline from "@mui/material/CssBaseline";
import Typography from "@mui/material/Typography";
import { ThemeProvider } from "@mui/material/styles";
import { subscribeHardwareChanged } from "./api/bridge";
import {
  getFanCurve,
  getFactoryCurve,
  getHardwareUsage,
  getFanSnapshot,
  isCustomizeMode,
  type FanCurve,
  type FanSnapshot,
  type HardwareUsage,
} from "./api/daemon";
import { Sidebar } from "./components/Sidebar";
import { SettingsDialog } from "./components/SettingsDialog";
import { WindowControls } from "./components/WindowControls";
import { FansCard } from "./components/FansCard";
import { RgbPage } from "./components/RgbPage";
import { PowerPage } from "./components/PowerPage";
import { HotkeysPage } from "./components/HotkeysPage";
import { DiskUsageCard, ResourceUsageCard } from "./components/ResourceUsageCard";
import { FanModeCard } from "./components/FanModeCard";
import { PerformanceCard } from "./components/PerformanceCard";
import { MuxCard } from "./components/MuxCard";
import { CurveCard } from "./components/CurveCard";
import { CurveHintCard } from "./components/CurveHintCard";
import { TelemetryCard } from "./components/TelemetryCard";
import { useWallpaper } from "./hooks/useWallpaper";
import { useLogo } from "./hooks/useLogo";
import { useWindowSize } from "./hooks/useWindowSize";
import { useDesignScale } from "./hooks/useDesignScale";
import { useFanRefresh } from "./hooks/useFanRefresh";
import { useMux } from "./hooks/useMux";
import {
  loadCompatibilityPrefs,
  readCompatibilityPrefs,
  useAppearance,
  useBlurPreference,
  useCloseBehavior,
  writeCompatibilityPrefs,
  type CompatibilityPrefs,
} from "./hooks/useAppSettings";
import { cssTriplet, withAccent } from "./lib/color";
import { enterAnimation } from "./motion";
import { buildTheme, glassSx } from "./theme";

const POLL_INTERVAL_MS = 2000;
const HISTORY_LEN = 60;

/** Pages the sidebar can select. */
type PageId = "overview" | "fans" | "rgb" | "power" | "hotkeys";

/** Header title per page. */
const PAGE_TITLES: Record<PageId, string> = {
  overview: "系统概览",
  fans: "风扇",
  rgb: "RGB 灯效",
  power: "电源与电池",
  hotkeys: "热键",
};

function isPageId(id: string): id is PageId {
  return id === "overview" || id === "fans" || id === "rgb" || id === "power" || id === "hotkeys";
}

/**
 * Glass dashboard over the daemon.
 *
 * Reads cached fan status from `clevod` and reads the curve once; the accent colour is
 * derived from the wallpaper. Hardware writes go through the daemon's PolicyKit gate.
 */
export default function App() {
  const { wallpaper, palette, isCustom, setWallpaperFromFile, resetWallpaper } = useWallpaper();
  const { blurEnabled, setting: blurSetting, setSetting: setBlurSetting } = useBlurPreference();
  const { appearance, update: updateAppearance } = useAppearance();
  const { closeBehavior, setCloseBehavior } = useCloseBehavior();
  const { logo, isCustom: logoIsCustom, setLogoFromFile, resetLogo } = useLogo(appearance.logoPath);
  const [compat, setCompat] = useState<CompatibilityPrefs>(readCompatibilityPrefs);

  // Reflect the persisted launch preferences once the backend answers.
  useEffect(() => {
    let cancelled = false;
    loadCompatibilityPrefs().then((prefs) => {
      if (!cancelled) setCompat(prefs);
    });
    return () => {
      cancelled = true;
    };
  }, []);
  // The wallpaper palette with the user's accent override applied, so every
  // consumer (gauge, curves, charts, sidebar, segmented buttons) follows it —
  // not just the MUI theme.
  const accentPalette = useMemo(
    () => withAccent(palette, appearance.accent),
    [palette, appearance.accent],
  );
  const theme = useMemo(
    () => buildTheme(accentPalette, blurEnabled, appearance),
    [accentPalette, blurEnabled, appearance],
  );

  // Keep the accent CSS variables in step with the override (the wallpaper hook
  // sets them from the raw palette; this restores the user's choice afterwards).
  useEffect(() => {
    const root = document.documentElement;
    root.style.setProperty("--accent", cssTriplet(accentPalette.primary));
    root.style.setProperty("--accent-2", cssTriplet(accentPalette.secondary));
  }, [accentPalette]);

  // Apply the UI zoom factor to the whole interface. `zoom` (supported by
  // WebKitGTK) scales fixed px sizes and MUI spacing too, unlike a root
  // font-size change which would only affect rem-based text. `scale` is a
  // percentage (100 = 1x).
  useEffect(() => {
    document.documentElement.style.zoom = appearance.scale === 100 ? "" : String(appearance.scale / 100);
  }, [appearance.scale]);

  // Keep the window size in step with the persisted display settings (applied
  // on startup and whenever the resolution changes).
  const resizeWindow = useWindowSize(appearance);

  // Scale the design surface onto the actual viewport. The surface height
  // follows the chosen aspect ratio, so 16:10 fills the window instead of
  // showing black bands above and below a 16:9 layout.
  const {
    scale: designScaleFactor,
    design: { width: designWidth, height: designHeight },
  } = useDesignScale(appearance.aspect);

  const updateCompat = useCallback((next: CompatibilityPrefs) => {
    setCompat(next);
    writeCompatibilityPrefs(next);
  }, []);
  const [settingsOpen, setSettingsOpen] = useState(false);

  const [snapshot, setSnapshot] = useState<FanSnapshot | null>(null);
  const [hardwareUsage, setHardwareUsage] = useState<HardwareUsage | null>(null);
  const [curve, setCurve] = useState<FanCurve | null>(null);
  const [factoryCurve, setFactoryCurve] = useState<FanCurve | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [active, setActive] = useState<PageId>("overview");
  const mux = useMux();
  const [cpuHistory, setCpuHistory] = useState<number[]>([]);
  const [gpuHistory, setGpuHistory] = useState<number[]>([]);
  const timer = useRef<number | null>(null);

  const applySnapshot = useCallback((snap: FanSnapshot) => {
    setSnapshot(snap);
    if (snap.freshness === "fresh") {
      if (snap.cpu.available) setCpuHistory((prev) => [...prev, snap.cpu.rpm].slice(-HISTORY_LEN));
      if (snap.gpu1.available) setGpuHistory((prev) => [...prev, snap.gpu1.rpm].slice(-HISTORY_LEN));
    }
  }, []);

  useFanRefresh(
    active === "overview" || active === "fans",
    applySnapshot,
    setError,
  );

  const refresh = useCallback(async () => {
    try {
      const [snap, usage] = await Promise.all([getFanSnapshot(), getHardwareUsage()]);
      applySnapshot(snap);
      setHardwareUsage(usage);
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  }, [applySnapshot]);

  // Initial load.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const [snap, cv, factory, usage] = await Promise.all([
          getFanSnapshot(),
          getFanCurve(),
          getFactoryCurve(),
          getHardwareUsage(),
        ]);
        if (cancelled) return;
        applySnapshot(snap);
        setCurve(cv);
        setFactoryCurve(factory);
        setHardwareUsage(usage);
        setError(null);
      } catch (e) {
        if (!cancelled) setError(String(e));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [applySnapshot]);

  /**
   * Re-read the curve from the EC.
   *
   * Called after a curve write so the card shows what the firmware actually
   * stored rather than echoing back what was sent.
   */
  const refreshCurve = useCallback(async () => {
    try {
      setCurve(await getFanCurve());
    } catch (e) {
      setError(String(e));
    }
  }, []);

  const refreshSnapshotOnly = useCallback(async () => {
    try {
      applySnapshot(await getFanSnapshot());
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  }, [applySnapshot]);

  // Periodic refresh.
  useEffect(() => {
    timer.current = window.setInterval(refresh, POLL_INTERVAL_MS);
    return () => {
      if (timer.current !== null) {
        window.clearInterval(timer.current);
        timer.current = null;
      }
    };
  }, [refresh]);

  // Instant refresh when a global hotkey or the tray mutates hardware modes.
  useEffect(() => {
    let activeSub = true;
    let release: (() => void) | null = null;
    void subscribeHardwareChanged(() => {
      if (activeSub) void refreshSnapshotOnly();
    }).then((unsub) => {
      if (activeSub) release = unsub;
      else unsub();
    });
    return () => {
      activeSub = false;
      release?.();
    };
  }, [refreshSnapshotOnly]);

  const navigate = (id: string) => {
    if (isPageId(id)) setActive(id);
  };

  return (
    <ThemeProvider theme={theme}>
      <CssBaseline />
      <Box
        sx={{
          position: "relative",
          height: "100vh",
          width: "100vw",
          overflow: "hidden",
          bgcolor: appearance.mode === "dark" ? "#000" : "#e9ebee",
          // The interface is laid out at a fixed 1600x900 design size and then
          // scaled to the viewport, so no window size can make it scroll.
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
        }}
      >
        {/* Outer box reserves the *scaled* footprint in the flex layout, so the
            design surface is never squeezed by the viewport being smaller than
            the design size. */}
        <Box
          sx={{
            position: "relative",
            width: `${designWidth * designScaleFactor}px`,
            height: `${designHeight * designScaleFactor}px`,
            flex: "0 0 auto",
            overflow: "hidden",
          }}
        >
          <Box
            data-testid="design-surface"
            sx={{
              position: "absolute",
              top: 0,
              left: 0,
              // The layout is exactly the design size for the active ratio
              // (1600x900 for 16:9, 1600x1000 for 16:10); only the paint is
              // scaled.
              width: `${designWidth}px`,
              height: `${designHeight}px`,
              transform: `scale(${designScaleFactor})`,
              transformOrigin: "top left",
              overflow: "hidden",
          }}
        >
          <Box
            sx={{
              position: "absolute",
              inset: 0,
              backgroundImage: `url(${wallpaper})`,
              backgroundSize: "cover",
              backgroundPosition: "center",
              transition: "opacity 700ms ease",
            }}
          />
          <Box
            sx={{
              position: "absolute",
              inset: 0,
              background:
                appearance.mode === "dark"
                  ? "linear-gradient(135deg, rgba(0,0,0,0.40), rgba(0,0,0,0.20), rgba(0,0,0,0.50))"
                  : "linear-gradient(135deg, rgba(255,255,255,0.30), rgba(255,255,255,0.10), rgba(255,255,255,0.40))",
            }}
          />

          <Box sx={{ position: "relative", zIndex: 10, display: "flex", height: "100%", width: "100%", gap: 2, p: 2 }}>
            <Sidebar
              palette={accentPalette}
              active={active}
              blur={blurEnabled}
              appearance={appearance}
              logo={logo}
              onNavigate={navigate}
              onOpenSettings={() => setSettingsOpen(true)}
            />

            <Box
              component="main"
              sx={{
                flex: 1,
                minWidth: 0,
                display: "flex",
                flexDirection: "column",
                gap: 2,
                borderRadius: 1,
                overflow: "hidden",
                // No scrolling: the design surface is a fixed 1600x900 and the
                // content fits inside it. `overflow: auto` would show a
                // scrollbar for a 1-2 px rounding overflow.
              }}
            >
            <Box
              component="header"
              data-tauri-drag-region
              sx={{
                ...glassSx(blurEnabled, appearance),
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                WebkitAppRegion: "drag",
                // Symmetric with the surface padding below and the sidebar, so
                // the visible top gap matches the left/right/bottom gaps.
                p: 2,
              }}
            >
              <Typography
                data-tauri-drag-region
                sx={{ fontSize: "1rem", fontWeight: 600, color: "text.primary" }}
              >
                {PAGE_TITLES[active]}
              </Typography>
              <WindowControls closeBehavior={closeBehavior} />
            </Box>

            {error && (
              <Alert severity="error" role="alert" data-testid="error">
                {error}
              </Alert>
            )}

            {active === "power" ? (
              <Box
                key="power"
                sx={{
                  animation: enterAnimation(appearance.animationSpeed, appearance.animationsEnabled),
                  willChange: "transform",
                  display: "flex",
                  flexDirection: "column",
                  flex: 1,
                  minHeight: 0,
                }}
              >
                <PowerPage onModeChanged={() => void refresh()} />
              </Box>
            ) : active === "hotkeys" ? (
              <Box
                key="hotkeys"
                sx={{
                  animation: enterAnimation(appearance.animationSpeed, appearance.animationsEnabled),
                  willChange: "transform",
                  display: "flex",
                  flexDirection: "column",
                  flex: 1,
                  minHeight: 0,
                }}
              >
                <HotkeysPage palette={accentPalette} onHardwareChanged={() => void refresh()} />
              </Box>
            ) : active === "rgb" ? (
              <Box
                key="rgb"
                sx={{
                  animation: enterAnimation(appearance.animationSpeed, appearance.animationsEnabled),
                  willChange: "transform",
                  display: "flex",
                  flexDirection: "column",
                  flex: 1,
                  minHeight: 0,
                }}
              >
                <RgbPage palette={accentPalette} />
              </Box>
            ) : snapshot ? (
              <Box
                key={active}
                sx={{
                  animation: enterAnimation(appearance.animationSpeed, appearance.animationsEnabled),
                  willChange: "transform",
                    display: "grid",
                    gridTemplateColumns: "1fr 1fr",
                    gridTemplateRows: active === "overview" ? "minmax(0, 1fr)" : "max-content max-content",
                    alignItems: "start",
                    gap: 2,
                    flex: 1,
                    minHeight: 0,
                    height: "100%",
                  }}
              >
                {active === "overview" ? (
                    <>
                      <Box sx={{ display: "grid", gridTemplateRows: "max-content max-content minmax(0, 1fr)", gap: 2, minHeight: 0, minWidth: 0, width: "100%", height: "100%" }}>
                        <FansCard
                          palette={accentPalette}
                          snapshot={snapshot}
                          usage={hardwareUsage}
                        />
                        <ResourceUsageCard
                          palette={accentPalette}
                          memoryPercent={hardwareUsage?.memory_percent ?? null}
                          swapPercent={hardwareUsage?.swap_percent ?? null}
                        />
                        <DiskUsageCard
                          palette={accentPalette}
                          disks={hardwareUsage?.disks ?? null}
                        />
                      </Box>
                      <Box sx={{ display: "grid", gap: 2, minHeight: 0, minWidth: 0, width: "100%" }}>
                        <PerformanceCard
                          palette={accentPalette}
                          snapshot={snapshot}
                          onRefresh={refresh}
                          onError={setError}
                        />
                        <MuxCard palette={accentPalette} mux={mux} motion={appearance} />
                      </Box>
                    </>
                  ) : (
                    <>
                      <Box sx={{ gridColumn: 1, gridRow: 1, minHeight: 0, minWidth: 0, width: "100%" }}>
                        <FanModeCard
                          palette={accentPalette}
                          snapshot={snapshot}
                          onRefresh={refresh}
                          onError={setError}
                        />
                      </Box>
                      <Box sx={{ gridColumn: 2, gridRow: "1 / span 2", minHeight: 0, minWidth: 0, width: "100%" }}>
                        {!isCustomizeMode(snapshot.fan_mode) ? (
                          <CurveHintCard palette={accentPalette} />
                        ) : curve ? (
                          <CurveCard
                            palette={accentPalette}
                            curve={curve}
                            factoryCurve={factoryCurve}
                            writable={snapshot.curve_writable}
                            onApplied={refreshCurve}
                            temps={{
                              cpu: snapshot.cpu.temp_c ?? undefined,
                              gpu1: snapshot.gpu1.temp_c ?? undefined,
                            }}
                          />
                        ) : (
                          <Typography sx={{ color: "text.disabled", fontSize: "0.75rem" }}>
                            风扇曲线不可用
                          </Typography>
                        )}
                      </Box>
                      <Box sx={{ gridColumn: 1, gridRow: 2, minHeight: 0, minWidth: 0, width: "100%" }}>
                        <TelemetryCard
                          palette={accentPalette}
                          cpuHistory={cpuHistory}
                          gpuHistory={gpuHistory}
                          freshness={snapshot.freshness}
                        />
                      </Box>
                    </>
                  )}
              </Box>
            ) : (
              <Typography data-testid="loading" sx={{ color: "text.disabled" }}>
                加载中…
              </Typography>
            )}
            </Box>
          </Box>
          </Box>
        </Box>

        <SettingsDialog
          open={settingsOpen}
          onClose={() => setSettingsOpen(false)}
          palette={accentPalette}
          onWallpaperChange={setWallpaperFromFile}
          onResetWallpaper={resetWallpaper}
          wallpaperIsCustom={isCustom}
          blurSetting={blurSetting}
          onBlurSettingChange={setBlurSetting}
          appearance={appearance}
          onAppearanceChange={updateAppearance}
          logo={logo}
          logoIsCustom={logoIsCustom}
          onLogoChange={setLogoFromFile}
          onLogoReset={resetLogo}
          compatibility={compat}
          onCompatibilityChange={updateCompat}
          closeBehavior={closeBehavior}
          onCloseBehaviorChange={setCloseBehavior}
          onResize={resizeWindow}
        />
      </Box>
    </ThemeProvider>
  );
}
