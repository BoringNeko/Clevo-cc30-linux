import { useState } from "react";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Tooltip from "@mui/material/Tooltip";
import SpeedIcon from "@mui/icons-material/Speed";
import CheckIcon from "@mui/icons-material/Check";
import { CardHeader, GlassCard } from "./GlassCard";
import {
  MODE4_PERF_MODE,
  PERF_MODE_CHOICES,
  setPerfMode,
  type FanSnapshot,
} from "../api/daemon";
import type { ExtractedPalette } from "../lib/color";
import { modeButtonSx } from "./modeButtonSx";

const BOOST_TOOLTIP = "需要 230 W 及以上电源，会绕过 180 W 降功保护";

export function isFullWidthPerfMode(value: number): boolean {
  return value === MODE4_PERF_MODE;
}

interface PerformanceCardProps {
  palette: ExtractedPalette;
  snapshot: FanSnapshot;
  onRefresh: () => void;
  onError: (message: string | null) => void;
}

export function PerformanceCard({ palette, snapshot, onRefresh, onError }: PerformanceCardProps) {
  const [busy, setBusy] = useState(false);
  const disabled = !snapshot.writable || busy;

  const apply = async (mode: string) => {
    setBusy(true);
    onError(null);
    try {
      await setPerfMode(mode);
    } catch (e) {
      onError(String(e));
    } finally {
      onRefresh();
      setBusy(false);
    }
  };

  return (
    <GlassCard sx={{ gap: 2.5 }}>
      <CardHeader icon={<SpeedIcon sx={{ fontSize: 16 }} />} title="性能模式" />
      <Box sx={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 1 }}>
        {PERF_MODE_CHOICES.map((choice) => {
          const active = snapshot.perf_mode === choice.value;
          const fullWidth = isFullWidthPerfMode(choice.value);
          const button = (
            <Button
              onClick={() => void apply(choice.mode)}
              disabled={disabled}
              variant="outlined"
              aria-pressed={active}
              startIcon={active ? <CheckIcon sx={{ fontSize: 15 }} /> : undefined}
              sx={modeButtonSx(palette.primary, active)}
            >
              {choice.label}
            </Button>
          );
          return (
            <Box
              key={choice.value}
              sx={fullWidth ? { gridColumn: "1 / -1" } : undefined}
            >
              {fullWidth ? (
                <Tooltip title={BOOST_TOOLTIP} arrow>
                  <Box component="span" sx={{ display: "block" }}>
                    {button}
                  </Box>
                </Tooltip>
              ) : (
                button
              )}
            </Box>
          );
        })}
      </Box>
    </GlassCard>
  );
}
