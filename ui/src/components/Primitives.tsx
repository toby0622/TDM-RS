import { Eye, EyeOff, Minus, Plus, X } from "lucide-react";
import { useEffect, useState } from "react";

interface TextInputProps
  extends Omit<React.InputHTMLAttributes<HTMLInputElement>, "onChange"> {
  value: string;
  onChange: (value: string) => void;
  mono?: boolean;
}

export function TextInput({
  value,
  onChange,
  mono = false,
  className = "",
  ...rest
}: TextInputProps) {
  return (
    <input
      type="text"
      value={value}
      onChange={(e) => onChange(e.target.value)}
      className={`tdm-field h-8 w-full rounded-md px-3 text-[12px] ${
        mono ? "font-mono" : ""
      } ${className}`}
      {...rest}
    />
  );
}

interface SecretInputProps
  extends Omit<React.InputHTMLAttributes<HTMLInputElement>, "onChange" | "type"> {
  value: string;
  onChange: (value: string) => void;
  allowClear?: boolean;
}

export function SecretInput({
  value,
  onChange,
  allowClear = false,
  className = "",
  ...rest
}: SecretInputProps) {
  const [revealed, setRevealed] = useState(false);

  return (
    <div className={`tdm-field flex h-8 w-full items-center gap-1 rounded-md px-2.5 ${className}`}>
      <input
        type={revealed ? "text" : "password"}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        autoComplete="off"
        spellCheck={false}
        className="tdm-field-inner min-w-0 flex-1 font-mono text-[12px]"
        {...rest}
      />
      {allowClear && value && (
        <button
          type="button"
          onClick={() => onChange("")}
          title="清除"
          aria-label="清除"
          className="tdm-btn-ghost flex h-6 w-6 shrink-0 items-center justify-center rounded"
        >
          <X className="h-3.5 w-3.5" />
        </button>
      )}
      <button
        type="button"
        onClick={() => setRevealed((v) => !v)}
        title={revealed ? "隱藏內容" : "顯示內容"}
        aria-label={revealed ? "隱藏內容" : "顯示內容"}
        aria-pressed={revealed}
        className="tdm-btn-ghost flex h-6 w-6 shrink-0 items-center justify-center rounded"
      >
        {revealed ? (
          <EyeOff className="h-3.5 w-3.5" />
        ) : (
          <Eye className="h-3.5 w-3.5" />
        )}
      </button>
    </div>
  );
}

interface TextAreaProps
  extends Omit<React.TextareaHTMLAttributes<HTMLTextAreaElement>, "onChange"> {
  value: string;
  onChange: (value: string) => void;
  mono?: boolean;
}

export function TextArea({
  value,
  onChange,
  mono = false,
  className = "",
  ...rest
}: TextAreaProps) {
  return (
    <textarea
      value={value}
      onChange={(e) => onChange(e.target.value)}
      className={`tdm-field w-full resize-y rounded-md px-3 py-2 text-[12px] leading-relaxed ${
        mono ? "font-mono" : ""
      } ${className}`}
      {...rest}
    />
  );
}

interface NumberInputProps {
  id?: string;
  ariaDescribedBy?: string;
  value: number | null;
  onChange: (next: number | null) => void;
  min?: number;
  max?: number;
  step?: number;
  nullable?: boolean;
  defaultValue?: number;
  placeholder?: string;
  unit?: string;
  widthClass?: string;
}

/**
 * Custom Swiss-precision numeric input with zero native browser spinner controls.
 * Supports free numeric typing, keyboard ArrowUp/ArrowDown stepping, and crisp +/- hairline steppers.
 */
export function NumberInput({
  id,
  ariaDescribedBy,
  value,
  onChange,
  min = 0,
  max = Number.MAX_SAFE_INTEGER,
  step = 1,
  nullable = false,
  defaultValue = min,
  placeholder = "",
  unit,
  widthClass = "w-44",
}: NumberInputProps) {
  const [draft, setDraft] = useState<string>(value === null ? "" : String(value));

  useEffect(() => {
    setDraft(value === null ? "" : String(value));
  }, [value]);

  const clamp = (n: number) => Math.min(max, Math.max(min, Math.floor(n)));

  const commitDraft = (raw: string) => {
    const trimmed = raw.trim();
    if (!trimmed) {
      if (nullable) {
        onChange(null);
        setDraft("");
      } else {
        const fallback = clamp(defaultValue);
        onChange(fallback);
        setDraft(String(fallback));
      }
      return;
    }
    const parsed = Number(trimmed);
    if (!Number.isFinite(parsed)) {
      setDraft(value === null ? "" : String(value));
      return;
    }
    if (nullable && parsed <= 0 && min === 0) {
      onChange(null);
      setDraft("");
      return;
    }
    const clamped = clamp(parsed);
    onChange(clamped);
    setDraft(String(clamped));
  };

  const stepBy = (delta: number) => {
    if (value === null) {
      if (delta > 0) {
        const next = clamp(Math.max(min, step));
        onChange(next);
        setDraft(String(next));
      }
      return;
    }
    const candidate = value + delta;
    if (nullable && candidate <= 0 && min === 0) {
      onChange(null);
      setDraft("");
      return;
    }
    const next = clamp(candidate);
    onChange(next);
    setDraft(String(next));
  };

  const canDecrement =
    value !== null && (nullable ? value > 0 : value > min);
  const canIncrement = value === null || value < max;

  return (
    <div
      className={`tdm-field inline-flex h-8 items-stretch overflow-hidden rounded-md ${widthClass}`}
    >
      <input
        id={id}
        aria-describedby={ariaDescribedBy}
        type="text"
        inputMode="numeric"
        value={draft}
        placeholder={placeholder}
        onChange={(e) => {
          const digitsOnly = e.target.value.replace(/[^\d]/g, "");
          setDraft(digitsOnly);
          if (!digitsOnly) {
            if (nullable) onChange(null);
            return;
          }
          const n = Number(digitsOnly);
          if (Number.isFinite(n) && n >= min && n <= max) {
            onChange(Math.floor(n));
          }
        }}
        onBlur={() => commitDraft(draft)}
        onKeyDown={(e) => {
          if (e.key === "ArrowUp") {
            e.preventDefault();
            stepBy(step);
          } else if (e.key === "ArrowDown") {
            e.preventDefault();
            stepBy(-step);
          } else if (e.key === "Enter") {
            commitDraft(draft);
          }
        }}
        className="tdm-field-inner min-w-0 flex-1 px-2.5 text-right tabular-nums text-[12px]"
      />
      {unit && (
        <span
          className="flex shrink-0 items-center pr-2 text-[11px] select-none"
          style={{ color: "var(--fg-muted)" }}
        >
          {unit}
        </span>
      )}
      <div
        className="flex shrink-0 items-stretch border-l"
        style={{ borderColor: "var(--border)" }}
      >
        <button
          type="button"
          tabIndex={-1}
          disabled={!canDecrement}
          onClick={() => stepBy(-step)}
          aria-label="減少"
          className="tdm-btn-ghost flex w-7 items-center justify-center border-r disabled:opacity-30"
          style={{ borderColor: "var(--border)" }}
        >
          <Minus className="h-3 w-3" />
        </button>
        <button
          type="button"
          tabIndex={-1}
          disabled={!canIncrement}
          onClick={() => stepBy(step)}
          aria-label="增加"
          className="tdm-btn-ghost flex w-7 items-center justify-center disabled:opacity-30"
        >
          <Plus className="h-3 w-3" />
        </button>
      </div>
    </div>
  );
}

interface RangeSliderProps {
  id?: string;
  ariaDescribedBy?: string;
  value: number;
  min: number;
  max: number;
  step?: number;
  onChange: (value: number) => void;
  unit?: string;
}

export function RangeSlider({
  id,
  ariaDescribedBy,
  value,
  min,
  max,
  step = 1,
  onChange,
  unit = "",
}: RangeSliderProps) {
  const pct =
    max > min
      ? Math.min(100, Math.max(0, ((value - min) / (max - min)) * 100))
      : 0;

  return (
    <div className="flex items-center gap-3">
      <div className="relative flex h-6 w-40 items-center">
        <div
          className="pointer-events-none absolute inset-x-0 h-1 overflow-hidden rounded-full"
          style={{ backgroundColor: "var(--track-bg)" }}
        >
          <div
            className="h-full rounded-full"
            style={{
              width: `${pct}%`,
              backgroundColor: "var(--accent)",
            }}
          />
        </div>
        <input
          id={id}
          aria-describedby={ariaDescribedBy}
          type="range"
          min={min}
          max={max}
          step={step}
          value={value}
          onChange={(e) => onChange(Number(e.target.value))}
          className="tdm-slider relative z-10 h-6 w-full"
        />
      </div>
      <span
        className="w-11 text-right tabular-nums text-[12px] font-medium"
        style={{ color: "var(--fg-primary)" }}
      >
        {value}
        {unit}
      </span>
    </div>
  );
}

export function ToggleSwitch({
  id,
  ariaDescribedBy,
  checked,
  onToggle,
}: {
  id?: string;
  ariaDescribedBy?: string;
  checked: boolean;
  onToggle: () => void;
}) {
  return (
    <button
      id={id}
      aria-describedby={ariaDescribedBy}
      type="button"
      role="switch"
      aria-checked={checked}
      onClick={onToggle}
      className="relative h-6 w-10 shrink-0 rounded-full transition-colors"
      style={{
        backgroundColor: checked ? "var(--accent)" : "var(--switch-off-bg)",
      }}
    >
      <span
        className={`absolute top-1 left-1 h-4 w-4 rounded-full bg-white shadow-xs transition-transform ${
          checked ? "translate-x-4" : "translate-x-0"
        }`}
      />
    </button>
  );
}

export function SegmentedControl<T extends string>({
  id,
  ariaLabel,
  ariaDescribedBy,
  options,
  value,
  onChange,
}: {
  id?: string;
  ariaLabel?: string;
  ariaDescribedBy?: string;
  options: { id: T; label: string }[];
  value: T;
  onChange: (next: T) => void;
}) {
  return (
    <div
      id={id}
      role="radiogroup"
      aria-label={ariaLabel}
      aria-describedby={ariaDescribedBy}
      className="inline-flex rounded-md border p-0.5"
      style={{
        backgroundColor: "var(--segment-track-bg)",
        borderColor: "var(--border)",
      }}
    >
      {options.map((opt) => {
        const active = value === opt.id;
        return (
          <button
            key={opt.id}
            type="button"
            role="radio"
            aria-checked={active}
            onClick={() => onChange(opt.id)}
            className="min-h-6 rounded-[5px] px-3 py-1 text-[12px] font-medium transition-colors"
            style={{
              backgroundColor: active ? "var(--bg-elevated)" : "transparent",
              color: active ? "var(--fg-primary)" : "var(--fg-secondary)",
              boxShadow: active ? "var(--segment-shadow)" : "none",
            }}
          >
            {opt.label}
          </button>
        );
      })}
    </div>
  );
}
