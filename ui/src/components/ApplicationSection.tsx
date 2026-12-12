import { useEffect, useState } from "react";
import Alert from "@mui/material/Alert";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import FormControl from "@mui/material/FormControl";
import IconButton from "@mui/material/IconButton";
import MenuItem from "@mui/material/MenuItem";
import Select from "@mui/material/Select";
import Switch from "@mui/material/Switch";
import Tooltip from "@mui/material/Tooltip";
import Typography from "@mui/material/Typography";
import RefreshIcon from "@mui/icons-material/Refresh";
import pkg from "../../package.json";
import { getAutostart, setAutostart } from "../api/autostart";
import { quitApp } from "../api/daemon";
import type { CloseBehavior } from "../hooks/useAppSettings";
import { SettingsRow } from "./SettingsRow";

interface ApplicationSectionProps {
  /** Called after the quit request is issued (so the dialog can close). */
  onQuit?: () => void;
  /** Action taken when closing the main window. */
  closeBehavior?: CloseBehavior;
  onCloseBehaviorChange?: (value: CloseBehavior) => void;
}

/**
 * Application-level actions.
 *
 * Users can choose whether closing the main window hides to the system tray or
 * exits the application entirely, toggle login autostart, inspect the app
 * version, or explicitly quit.
 */
export function ApplicationSection({
  onQuit,
  closeBehavior = "tray",
  onCloseBehaviorChange,
}: ApplicationSectionProps) {
  const [autostart, setAutostartState] = useState<boolean | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    let active = true;
    setPending(true);
    setError(null);
    void getAutostart()
      .then((enabled) => {
        if (active) setAutostartState(enabled);
      })
      .catch((cause: unknown) => {
        if (active) setError(`无法读取自启动设置：${String(cause)}`);
      })
      .finally(() => {
        if (active) setPending(false);
      });
    return () => { active = false; };
  }, [reload]);

  async function toggleAutostart(enabled: boolean) {
    setPending(true);
    setError(null);
    try {
      setAutostartState(await setAutostart(enabled));
    } catch (cause: unknown) {
      setError(`无法保存自启动设置：${String(cause)}`);
    } finally {
      setPending(false);
    }
  }

  return (
    <Box>
      <SettingsRow title="登录时自动启动" description="仅驻留系统托盘">
        <Switch
          checked={autostart === true}
          disabled={autostart === null || pending}
          onChange={(_, enabled) => { void toggleAutostart(enabled); }}
          slotProps={{ input: { "aria-label": "登录时自动启动" } }}
        />
      </SettingsRow>
      {error && (
        <Alert
          severity="error"
          sx={{ my: 1, fontSize: "0.75rem", overflowWrap: "anywhere" }}
          action={
            <Tooltip title="重新读取">
              <IconButton
                aria-label="重新读取自启动设置"
                size="small"
                disabled={pending}
                onClick={() => setReload((value) => value + 1)}
              >
                <RefreshIcon fontSize="small" />
              </IconButton>
            </Tooltip>
          }
        >
          {error}
        </Alert>
      )}
      <SettingsRow
        title="关闭窗口的行为"
        description={
          closeBehavior === "quit"
            ? "点击关闭按钮将直接结束控制中心进程并移除托盘图标；风扇与性能模式由固件保持，全局热键会随进程停止。"
            : "点击关闭按钮会把窗口隐藏到系统托盘，应用继续在后台运行，托盘菜单与全局热键保持可用。"
        }
      >
        <FormControl size="small" sx={{ minWidth: 140 }}>
          <Select
            value={closeBehavior}
            onChange={(event) => onCloseBehaviorChange?.(event.target.value as CloseBehavior)}
            inputProps={{ "aria-label": "关闭窗口的行为" }}
            sx={{ fontSize: "0.75rem" }}
          >
            <MenuItem value="tray">隐藏到托盘</MenuItem>
            <MenuItem value="quit">退出应用程序</MenuItem>
          </Select>
        </FormControl>
      </SettingsRow>

      <SettingsRow
        title="退出应用程序"
        description="结束控制中心进程并移除托盘图标。风扇与性能模式由固件保持，不受影响。"
      >
        <Button
          variant="outlined"
          color="error"
          onClick={() => {
            onQuit?.();
            void quitApp().catch(() => {
              /* not running under Tauri */
            });
          }}
          sx={{ fontSize: "0.75rem" }}
        >
          退出
        </Button>
      </SettingsRow>

      <SettingsRow title="版本号" description="Clevo Control Center">
        <Typography
          sx={{
            fontSize: "0.75rem",
            color: "text.secondary",
            fontFamily: "monospace",
            fontVariantNumeric: "tabular-nums",
          }}
        >
          v{pkg.version}
        </Typography>
      </SettingsRow>
    </Box>
  );
}
