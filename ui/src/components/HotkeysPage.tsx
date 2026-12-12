import { useCallback, useEffect, useState } from "react";
import Alert from "@mui/material/Alert";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Divider from "@mui/material/Divider";
import FormControlLabel from "@mui/material/FormControlLabel";
import IconButton from "@mui/material/IconButton";
import MenuItem from "@mui/material/MenuItem";
import Switch from "@mui/material/Switch";
import TextField from "@mui/material/TextField";
import Tooltip from "@mui/material/Tooltip";
import Typography from "@mui/material/Typography";
import AddIcon from "@mui/icons-material/Add";
import ContentCopyIcon from "@mui/icons-material/ContentCopy";
import DeleteIcon from "@mui/icons-material/Delete";
import KeyboardCommandKeyIcon from "@mui/icons-material/KeyboardCommandKey";
import PlayArrowIcon from "@mui/icons-material/PlayArrow";
import RefreshIcon from "@mui/icons-material/Refresh";
import RestartAltIcon from "@mui/icons-material/RestartAlt";
import TuneIcon from "@mui/icons-material/Tune";
import {
  getHotkeys,
  rescanHotkeyDevices,
  resetHotkeys,
  saveHotkeys,
  setHotkeyRecording,
  triggerHotkeyAction,
  type HotkeyBinding,
  type HotkeySnapshot,
} from "../api/hotkeys";
import { rgbString, type ExtractedPalette } from "../lib/color";
import {
  actionMeta,
  captureKeyChord,
  formatChordDisplay,
  HOTKEY_ACTIONS,
} from "../lib/hotkeys";
import { CardHeader, GlassCard } from "./GlassCard";

interface HotkeysPageProps {
  palette: ExtractedPalette;
  onHardwareChanged?: () => void;
}

const INPUT_GROUP_CMD = 'sudo usermod -aG input "$USER"';

/**
 * Global hotkeys and XDG OSD management page ("热键").
 *
 * Users click any key badge to record a physical key chord directly inside the
 * UI; saving writes `~/.config/clevo-cc/hotkeys.toml` and hot-reloads the
 * backend's read-only `evdev` listener without restarting the app.
 */
export function HotkeysPage({ palette, onHardwareChanged }: HotkeysPageProps) {
  const [snapshot, setSnapshot] = useState<HotkeySnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // `recordingTarget`: either an existing row index or `"new"` for the add-row composer.
  const [recordingTarget, setRecordingTarget] = useState<number | "new" | null>(null);
  const [recordingPreview, setRecordingPreview] = useState<string>("请按下组合键…");
  const [newAction, setNewAction] = useState<string>("cycle-fan");
  const [newKey, setNewKey] = useState<string>("");
  const [copiedCmd, setCopiedCmd] = useState(false);

  const load = useCallback(async () => {
    try {
      const next = await getHotkeys();
      setSnapshot(next);
      setError(null);
    } catch (cause) {
      setError(`无法读取热键配置：${String(cause)}`);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const stopRecording = useCallback(() => {
    setRecordingTarget(null);
    setRecordingPreview("请按下组合键…");
    void setHotkeyRecording(false).catch(() => {});
  }, []);

  const startRecording = useCallback((target: number | "new") => {
    setError(null);
    setNotice(null);
    setRecordingTarget(target);
    setRecordingPreview("请按下组合键（Esc 取消）…");
    void setHotkeyRecording(true).catch(() => {});
  }, []);

  // Make sure leaving the page always unpauses the background listener.
  useEffect(() => {
    return () => {
      void setHotkeyRecording(false).catch(() => {});
    };
  }, []);

  const persist = useCallback(
    async (
      patch: Partial<Pick<HotkeySnapshot, "enabled" | "osd" | "debounce_ms" | "osd_timeout_ms" | "bindings">>,
      successMessage?: string,
    ) => {
      if (!snapshot) return;
      setBusy(true);
      setError(null);
      setNotice(null);
      try {
        const updated = await saveHotkeys({
          enabled: patch.enabled ?? snapshot.enabled,
          osd: patch.osd ?? snapshot.osd,
          debounce_ms: patch.debounce_ms ?? snapshot.debounce_ms,
          osd_timeout_ms: patch.osd_timeout_ms ?? snapshot.osd_timeout_ms,
          bindings: patch.bindings ?? snapshot.bindings,
        });
        setSnapshot(updated);
        if (successMessage) setNotice(successMessage);
      } catch (cause) {
        setError(String(cause));
      } finally {
        setBusy(false);
      }
    },
    [snapshot],
  );

  // Capture physical keys while a row or composer is in recording mode.
  useEffect(() => {
    if (recordingTarget === null) return;
    const onKeyDown = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      const result = captureKeyChord(event);
      if (result.kind === "cancel") {
        stopRecording();
        return;
      }
      if (result.kind === "modifier-only") {
        setRecordingPreview(result.preview);
        return;
      }
      if (result.kind === "unsupported") {
        setError(`暂不支持录制按键 ${result.code}，请换用字母、数字、F1–F24 或小键盘按键`);
        stopRecording();
        return;
      }
      const chord = result.chord;
      stopRecording();
      if (recordingTarget === "new") {
        setNewKey(chord);
        return;
      }
      if (snapshot) {
        const nextBindings: HotkeyBinding[] = snapshot.bindings.map((binding, idx) =>
          idx === recordingTarget ? { ...binding, key: chord } : binding,
        );
        void persist({ bindings: nextBindings }, `已更新热键为 ${formatChordDisplay(chord)}`);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [recordingTarget, snapshot, persist, stopRecording]);

  const handleDelete = (index: number) => {
    if (!snapshot) return;
    const nextBindings = snapshot.bindings.filter((_, idx) => idx !== index);
    void persist({ bindings: nextBindings }, "已移除热键绑定");
  };

  const handleAdd = () => {
    if (!snapshot || !newKey.trim()) return;
    const nextBindings = [...snapshot.bindings, { key: newKey.trim(), action: newAction }];
    void persist({ bindings: nextBindings }, `已添加热键 ${formatChordDisplay(newKey)}`).then(() => {
      setNewKey("");
    });
  };

  const handleReset = async () => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const updated = await resetHotkeys();
      setSnapshot(updated);
      setNotice("已恢复默认键位");
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  const handleRescan = async () => {
    setBusy(true);
    setError(null);
    try {
      const updated = await rescanHotkeyDevices();
      setSnapshot(updated);
      setNotice(
        updated.readable_devices.length > 0
          ? `已接入 ${updated.readable_devices.length} 个输入设备`
          : "未检测到可读输入设备",
      );
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  const handleTrigger = async (action: string) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const message = await triggerHotkeyAction(action);
      setNotice(message);
      onHardwareChanged?.();
      await load();
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  const copyCommand = async () => {
    try {
      await navigator.clipboard.writeText(INPUT_GROUP_CMD);
      setCopiedCmd(true);
      window.setTimeout(() => setCopiedCmd(false), 1800);
    } catch {
      setNotice(`请手动复制：${INPUT_GROUP_CMD}`);
    }
  };

  return (
    <Box
      sx={{
        display: "grid",
        gridTemplateColumns: "minmax(340px, 0.9fr) minmax(0, 1.45fr)",
        gap: 2,
        flex: 1,
        minHeight: 0,
        alignItems: "stretch",
      }}
    >
      {/* Left column: listener switches, evdev status, Windows default sync info */}
      <Box sx={{ display: "flex", flexDirection: "column", gap: 2, minHeight: 0, overflowY: "auto", pr: 0.25 }}>
        <GlassCard sx={{ gap: 2 }}>
          <Box sx={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 1 }}>
            <CardHeader icon={<TuneIcon sx={{ fontSize: 18 }} />} title="全局热键与 OSD" />
            <Tooltip title="重新扫描输入设备">
              <IconButton
                size="small"
                aria-label="重新扫描输入设备"
                disabled={busy}
                onClick={() => void handleRescan()}
              >
                <RefreshIcon fontSize="small" />
              </IconButton>
            </Tooltip>
          </Box>

          {!snapshot && !error && (
            <Typography variant="body2" color="text.secondary">
              加载热键配置中…
            </Typography>
          )}

          {snapshot && (
            <>
              <Box sx={{ display: "flex", flexDirection: "column", gap: 0.5 }}>
                <FormControlLabel
                  control={
                    <Switch
                      checked={snapshot.enabled}
                      disabled={busy}
                      onChange={(_, checked) =>
                        void persist({ enabled: checked }, checked ? "已启用全局热键" : "已暂停全局热键")
                      }
                      slotProps={{ input: { "aria-label": "启用全局热键" } }}
                    />
                  }
                  label="启用全局热键（缩回托盘后仍生效）"
                />
                <FormControlLabel
                  control={
                    <Switch
                      checked={snapshot.osd}
                      disabled={busy}
                      onChange={(_, checked) =>
                        void persist({ osd: checked }, checked ? "已启用桌面 OSD 通知" : "已关闭桌面 OSD 通知")
                      }
                      slotProps={{ input: { "aria-label": "触发时显示桌面 OSD" } }}
                    />
                  }
                  label="触发时显示桌面 OSD 通知"
                />
              </Box>

              <Box sx={{ display: "flex", alignItems: "center", justifyContent: "flex-start" }}>
                <Button
                  size="small"
                  variant="outlined"
                  startIcon={<RestartAltIcon />}
                  disabled={busy}
                  onClick={() => void handleReset()}
                  sx={{ fontSize: "0.75rem" }}
                >
                  恢复默认
                </Button>
              </Box>

              {snapshot.permission_hint && (
                <Alert
                  severity="warning"
                  sx={{ fontSize: "0.75rem", overflowWrap: "anywhere" }}
                  action={
                    <Tooltip title={copiedCmd ? "已复制" : "复制授权命令"}>
                      <IconButton size="small" aria-label="复制授权命令" onClick={() => void copyCommand()}>
                        <ContentCopyIcon fontSize="small" />
                      </IconButton>
                    </Tooltip>
                  }
                >
                  {snapshot.permission_hint}
                </Alert>
              )}
            </>
          )}
        </GlassCard>

        {error && (
          <Alert severity="error" role="alert" onClose={() => setError(null)} sx={{ fontSize: "0.8rem" }}>
            {error}
          </Alert>
        )}
        {notice && (
          <Alert severity="success" onClose={() => setNotice(null)} sx={{ fontSize: "0.8rem" }}>
            {notice}
          </Alert>
        )}
      </Box>

      {/* Right column: interactive key recorder list + add new binding */}
      <GlassCard sx={{ gap: 1.5, minHeight: 0, display: "flex", flexDirection: "column" }}>
        <CardHeader icon={<KeyboardCommandKeyIcon sx={{ fontSize: 18 }} />} title="快捷键映射" />

        <Box sx={{ flex: 1, minHeight: 0, overflowY: "auto", display: "flex", flexDirection: "column", gap: 1, pr: 0.5 }}>
          {snapshot?.bindings.map((binding, index) => {
            const meta = actionMeta(binding.action);
            const isRecording = recordingTarget === index;
            return (
              <Box
                key={`${binding.action}-${binding.key}-${index}`}
                sx={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 1.5,
                  px: 1.5,
                  py: 1.1,
                  borderRadius: 1.25,
                  border: "1px solid",
                  borderColor: isRecording ? rgbString(palette.primary, 0.8) : "divider",
                  backgroundColor: isRecording ? rgbString(palette.primary, 0.14) : "transparent",
                }}
              >
                <Box sx={{ minWidth: 0, flex: 1 }}>
                  <Typography sx={{ fontSize: "0.875rem", fontWeight: 600, color: "text.primary" }}>
                    {meta.label}
                  </Typography>
                  <Typography sx={{ fontSize: "0.75rem", color: "text.secondary" }}>
                    {meta.description}
                  </Typography>
                </Box>

                <Box sx={{ display: "flex", alignItems: "center", gap: 0.75, flexShrink: 0 }}>
                  <Button
                    size="small"
                    variant={isRecording ? "contained" : "outlined"}
                    disabled={busy}
                    aria-label={`录制 ${meta.label} 快捷键`}
                    onClick={() => (isRecording ? stopRecording() : startRecording(index))}
                    sx={{
                      minWidth: 168,
                      fontSize: "0.75rem",
                      fontFamily: "monospace",
                      textTransform: "none",
                      borderColor: isRecording ? rgbString(palette.primary, 0.9) : "divider",
                      backgroundColor: isRecording ? rgbString(palette.primary, 0.35) : "transparent",
                      color: isRecording ? "#fff" : "text.primary",
                    }}
                  >
                    {isRecording ? recordingPreview : formatChordDisplay(binding.key)}
                  </Button>
                  <Tooltip title="立即测试触发">
                    <IconButton
                      size="small"
                      aria-label={`测试 ${meta.label}`}
                      disabled={busy}
                      onClick={() => void handleTrigger(binding.action)}
                    >
                      <PlayArrowIcon fontSize="small" />
                    </IconButton>
                  </Tooltip>
                  <Tooltip title="删除绑定">
                    <IconButton
                      size="small"
                      aria-label={`删除 ${meta.label}`}
                      disabled={busy}
                      onClick={() => handleDelete(index)}
                    >
                      <DeleteIcon fontSize="small" />
                    </IconButton>
                  </Tooltip>
                </Box>
              </Box>
            );
          })}
          {snapshot && snapshot.bindings.length === 0 && (
            <Typography variant="body2" color="text.secondary" sx={{ py: 3, textAlign: "center" }}>
              当前没有热键绑定，可在下方添加或点击左侧「恢复默认」。
            </Typography>
          )}
        </Box>

        <Divider sx={{ borderColor: "divider" }} />

        {/* Add-binding composer */}
        <Box sx={{ display: "flex", alignItems: "center", gap: 1.25, flexWrap: "wrap" }}>
          <TextField
            select
            size="small"
            label="新增动作"
            value={newAction}
            onChange={(e) => setNewAction(e.target.value)}
            sx={{ minWidth: 210, flex: 1 }}
          >
            {HOTKEY_ACTIONS.map((entry) => (
              <MenuItem key={entry.id} value={entry.id}>
                {entry.label}
              </MenuItem>
            ))}
          </TextField>

          <Button
            size="small"
            variant={recordingTarget === "new" ? "contained" : "outlined"}
            disabled={busy}
            aria-label="录制新快捷键"
            onClick={() => (recordingTarget === "new" ? stopRecording() : startRecording("new"))}
            sx={{
              minWidth: 185,
              height: 40,
              fontSize: "0.75rem",
              fontFamily: "monospace",
              textTransform: "none",
            }}
          >
            {recordingTarget === "new"
              ? recordingPreview
              : newKey
                ? formatChordDisplay(newKey)
                : "点击录制新组合键"}
          </Button>

          <Button
            size="small"
            variant="contained"
            startIcon={<AddIcon />}
            disabled={busy || !newKey.trim()}
            onClick={handleAdd}
            sx={{ height: 40, px: 2 }}
          >
            添加
          </Button>
        </Box>
      </GlassCard>
    </Box>
  );
}
