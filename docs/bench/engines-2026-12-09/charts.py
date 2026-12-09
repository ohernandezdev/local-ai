#!/usr/bin/env python3
"""Three charts (1600x900, dark, Spanish) for X from results.json: decode by task, prefill, RAM/VRAM.
usage: uv run --with matplotlib python charts.py"""
import json, os
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
from matplotlib import font_manager

H = os.path.dirname(os.path.abspath(__file__))
R = json.load(open(f"{H}/results.json"))
BG, FG, MUTED, GRID = "#0e1114", "#f2f4f7", "#9aa4b2", "#262c33"
COL = {"basalt": "#ff6b2c", "strata": "#5b8def", "ollama": "#8a919c"}
LBL = {"basalt": "Basalt 0.7.1 · NVFP4", "strata": "Strata 0.2.29 · UD-IQ4_XS", "ollama": "Ollama 0.40.21 · UD-IQ4_XS"}
ORDER = ["basalt", "strata", "ollama"]
SUB = "Qwen4-35B-A3B en una RTX 5080 16 GB · Ryzen 7 9800X3D · 64 GB RAM"
FOOT = ("Temperatura 1.0, contexto 262k, KV a 8 bits, decodificación especulativa activada en los tres. "
        "Mismo GGUF en Strata y Ollama; Basalt usa su pack NVFP4. Ollama medido en otra sesión.")
fam = "DejaVu Sans"
for f in ("Inter", "Noto Sans", "Ubuntu"):
    if any(f == x.name for x in font_manager.fontManager.ttflist): fam = f; break
plt.rcParams.update({"font.family": fam, "text.color": FG, "axes.labelcolor": FG, "xtick.color": FG, "ytick.color": FG})

def es(v, d=0):  # Spanish number format: 18.372 / 2,6
    s = f"{v:,.{d}f}"
    return s.replace(",", "X").replace(".", ",").replace("X", ".")

def frame(title, foot=FOOT, bottom=0.14):
    fig = plt.figure(figsize=(16, 9), dpi=100, facecolor=BG)
    fig.text(0.05, 0.92, title, fontsize=40, weight="bold", color=FG)
    fig.text(0.05, 0.865, SUB, fontsize=21, color=MUTED)
    fig.text(0.05, 0.035, foot, fontsize=14, color=MUTED, wrap=True)
    ax = fig.add_axes([0.05, bottom, 0.9, 0.80 - bottom], facecolor=BG)
    for s in ax.spines.values(): s.set_visible(False)
    ax.tick_params(length=0)
    return fig, ax

def legend(fig, keys=ORDER):
    x = 0.05
    for k in keys:
        fig.patches.append(plt.Rectangle((x, 0.815), 0.014, 0.025, color=COL[k], transform=fig.transFigure, figure=fig))
        fig.text(x + 0.02, 0.818, LBL[k], fontsize=18, color=FG, weight="bold" if k == "basalt" else "normal")
        x += 0.30

# 1. decode by task
tasks = [("short_chat", "Chat"), ("code", "Escribir código"), ("long_answer", "Respuesta larga"), ("edit", "Editar código")]
mx = max(R["basalt"]["decode"][t] / R["ollama"]["decode"][t] for t, _ in tasks)
fig, ax = frame(f"Basalt genera hasta {es(mx, 0)}× más rápido que Ollama", bottom=0.22)
legend(fig)
w = 0.26
top = max(R[k]["decode"][t] for k in ORDER for t, _ in tasks)
for i, (t, name) in enumerate(tasks):
    for j, k in enumerate(ORDER):
        v = R[k]["decode"][t]; x = i + (j - 1) * w
        ax.bar(x, v, w * 0.92, color=COL[k], zorder=2)
        ax.text(x, v + top * 0.015, es(v), ha="center", va="bottom", fontsize=20 if k == "basalt" else 17,
                weight="bold" if k == "basalt" else "normal", color=FG if k == "basalt" else MUTED)
    m = R["basalt"]["decode"][t] / R["ollama"]["decode"][t]
    ax.text(i, -top * 0.2, f"×{es(m, 1)} vs Ollama", ha="center", fontsize=16, color=COL["basalt"], weight="bold")
ax.set_xticks(range(len(tasks)), [n for _, n in tasks], fontsize=22)
ax.tick_params(axis="x", pad=12)
ax.set_ylim(0, top * 1.12); ax.set_yticks([])
ax.text(-0.45, top * 1.08, "tokens por segundo (más es mejor)", fontsize=16, color=MUTED)
fig.savefig(f"{H}/chart-1-velocidad.png", facecolor=BG); plt.close(fig)

# 2. prefill (reading a ~20k-token prompt)
fig, ax = frame("Basalt lee un prompt de 20k tokens en ~1 segundo")
vals = [R[k]["prefill"] for k in ORDER]
secs = [R[k]["prefill_s"] for k in ORDER]
y = list(range(len(ORDER)))[::-1]
for yy, k, v, s in zip(y, ORDER, vals, secs):
    ax.barh(yy, v, 0.5, color=COL[k], zorder=2)
    ax.text(v + max(vals) * 0.012, yy, f"{es(v)} tok/s  ·  {es(s, 1)} s", va="center", fontsize=24 if k == "basalt" else 20,
            weight="bold" if k == "basalt" else "normal", color=FG if k == "basalt" else MUTED)
ax.set_yticks([])
for yy, k in zip(y, ORDER): ax.text(0, yy + 0.43, LBL[k], fontsize=19, color=FG, weight="bold" if k == "basalt" else "normal")
ax.set_xlim(0, max(vals) * 1.42); ax.set_xticks([]); ax.set_ylim(-0.4, 2.95)
m1, m2 = R["basalt"]["prefill"] / R["strata"]["prefill"], R["basalt"]["prefill"] / R["ollama"]["prefill"]
fig.text(0.05, 0.818, f"Lectura del prompt (prefill): ×{es(m1, 1)} sobre Strata, ×{es(m2, 0)} sobre Ollama", fontsize=20, color=COL["basalt"], weight="bold")
fig.savefig(f"{H}/chart-2-prefill.png", facecolor=BG); plt.close(fig)

# 3. RAM / VRAM
M2 = ["basalt", "strata"]
fig, ax = frame(f"Basalt: {es(R['strata']['ram'] - R['basalt']['ram'], 0)} GB menos de RAM que Strata",
               foot="Pico durante la misma prueba de velocidad: contexto 262k, KV a 8 bits. Strata con el GGUF UD-IQ4_XS de Unsloth; Basalt con su pack NVFP4.")
legend(fig, M2)
groups = [("ram", "RAM del motor (pico)"), ("vram", "VRAM (pico)")]
top = max(R[k][g] for k in M2 for g, _ in groups)
w2 = 0.34
for i, (g, name) in enumerate(groups):
    for j, k in enumerate(M2):
        v = R[k][g]; x = i + (j - 0.5) * w2; w = w2
        ax.bar(x, v, w * 0.92, color=COL[k], zorder=2)
        ax.text(x, v + top * 0.015, f"{es(v, 1)} GB", ha="center", va="bottom", fontsize=20 if k == "basalt" else 17,
                weight="bold" if k == "basalt" else "normal", color=FG if k == "basalt" else MUTED)
ax.set_xticks(range(len(groups)), [n for _, n in groups], fontsize=22)
ax.set_ylim(0, top * 1.15); ax.set_yticks([])
ax.text(-0.45, top * 1.1, "GB (menos es mejor) · tope de RAM del motor: 38 GB", fontsize=16, color=MUTED)
fig.savefig(f"{H}/chart-3-memoria.png", facecolor=BG); plt.close(fig)
print("ok")
