#!/usr/bin/env python3
"""
studio_notebook_gen.py — ToS-Compliant Google Colab Notebook Generator for Xavier Training Studio.

Generates self-contained Jupyter Notebooks (nbformat 4) optimized for Google AI Pro & Ultra
subscriptions with automatic GPU detection (T4 / L4 / A100):
  1. `slm_lora_gguf`         : QLoRA/LoRA fine-tuning -> merged GGUF (F16) + SHA-256 manifest
  2. `custom_embedding_onnx` : Contrastive / Matryoshka 768d fine-tuning -> ONNX (ADR-042) + SHA-256 manifest

Strict ToS & Privacy Rules:
  - Interactive notebook ONLY (user opens Colab and runs on their own Google account).
  - ZERO remote inference servers, ZERO ngrok/tunnels, ZERO headless click automation.
  - Fails closed if `p3_audit_report.json` is missing, not passed, or has `secrets_remaining > 0`.
"""

from __future__ import annotations

import argparse
import math
import re
import json
import sys
from pathlib import Path
from typing import Any


GPU_AUTODETECT_CELL = [
    "# 1. Auto-detect GPU tier allocated by your Google AI Pro / Ultra / Colab runtime\n",
    "import torch\n",
    "assert torch.cuda.is_available(), 'Enable GPU in Colab: Runtime -> Change runtime type -> GPU'\n",
    "gpu_name = torch.cuda.get_device_name(0)\n",
    "vram_gb = torch.cuda.get_device_properties(0).total_memory / (1024 ** 3)\n",
    "if 'A100' in gpu_name or vram_gb >= 35:\n",
    "    GPU_PROFILE = {'tier': 'A100', 'batch_size': 8, 'grad_accum': 2, 'bf16': True, 'fp16': False, 'max_seq': 1024}\n",
    "elif 'L4' in gpu_name or vram_gb >= 20:\n",
    "    GPU_PROFILE = {'tier': 'L4', 'batch_size': 4, 'grad_accum': 4, 'bf16': True, 'fp16': False, 'max_seq': 768}\n",
    "else:\n",
    "    GPU_PROFILE = {'tier': 'T4', 'batch_size': 2, 'grad_accum': 4, 'bf16': False, 'fp16': True, 'max_seq': 512}\n",
    "print(f'[Xavier Studio] Detected GPU: {gpu_name} ({vram_gb:.1f} GB) -> Profile: {GPU_PROFILE}')\n",
]


def verify_p3_audit_file(audit_path: Path) -> dict[str, Any]:
    if not audit_path.exists():
        raise FileNotFoundError(f"Privacy Level P3 audit missing: {audit_path}")
    data = json.loads(audit_path.read_text(encoding="utf-8"))
    if (data.get("privacy_level") != "P3" or data.get("passed") is not True
            or type(data.get("secrets_remaining")) is not int or data["secrets_remaining"] != 0):
        raise ValueError("Privacy Level P3 gate FAILED: secrets_remaining > 0 or audit not passed")
    if type(data.get("included_records")) is not int or data["included_records"] <= 0:
        raise ValueError("Privacy Level P3 gate FAILED: 0 included_records")
    return data


def build_notebook(
    target: str,
    run_id: str,
    base_model: str,
    expert_name: str,
    train_sha256: str,
    epochs: int = 3,
    learning_rate: float = 2e-4,
    lora_rank: int = 16,
    embedding_dim: int = 768,
) -> dict[str, Any]:
    if not re.fullmatch("[0-9a-f]{64}", train_sha256):
        raise ValueError("Expected SHA-256 for the audited JSONL")
    if target not in {"slm_lora_gguf", "custom_embedding_onnx"}:
        raise ValueError(f"Unsupported target: {target}")

    for value in (run_id, expert_name):
        if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_-]{0,95}", value):
            raise ValueError("Invalid run or artifact name")
    if not re.fullmatch(r"[\w-]+/[\w-][\w.-]*", base_model, re.ASCII) or ".." in base_model:
        raise ValueError("Expected a model repository ID")
    if not (1 <= epochs <= 20 and 1 <= lora_rank <= 256 and math.isfinite(learning_rate)
            and 0 < learning_rate <= 1 and embedding_dim == 768):
        raise ValueError("Invalid training settings")

    drive_dir = f"/content/drive/MyDrive/Xavier-Studio/{run_id}"

    mount_cell = [
        "# 2. Mount your own Google Drive (where Xavier Studio uploaded the P3 sanitized dataset)\n",
        "from google.colab import drive\n",
        "import os, json, hashlib\n",
        "drive.mount('/content/drive')\n",
        f"WORK_DIR = '{drive_dir}'\n",
        "TRAIN_JSONL = os.path.join(WORK_DIR, 'train.jsonl')\n",
        "assert os.path.exists(TRAIN_JSONL), f'Missing {TRAIN_JSONL}. Upload bundle from Xavier Studio first.'\n",
        f"EXPECTED_SHA256 = '{train_sha256}'\n",
        "with open(TRAIN_JSONL, 'rb') as dataset_file:\n",
        "    audited_data = dataset_file.read()\n",
        "if hashlib.sha256(audited_data).hexdigest() != EXPECTED_SHA256:\n",
        "    raise ValueError('Dataset differs from the P3 audit')\n",
        "import tempfile\n",
        "with tempfile.NamedTemporaryFile(suffix='.jsonl', delete=False) as local:\n",
        "    local.write(audited_data)\n",
        "    TRAIN_JSONL = local.name\n",
        "del audited_data\n",
        "print(f'[Xavier Studio] Loaded P3 dataset from {TRAIN_JSONL}')\n",
    ]

    if target == "slm_lora_gguf":
        install_cell = [
            "# 0. Install fine-tuning dependencies (interactive session)\n",
            "!pip install -q --upgrade pip\n",
            "!pip install -q torch transformers datasets peft accelerate bitsandbytes\n",
            "!git clone --depth 1 https://github.com/ggerganov/llama.cpp.git /tmp/llama_cpp\n",
            "!pip install -q -r /tmp/llama_cpp/requirements.txt\n",
        ]
        train_cell = [
            "# 3. Train Xavier SLM Micro-Expert with LoRA (Auto-tuned for T4 / L4 / A100)\n",
            "from datasets import load_dataset\n",
            "from transformers import AutoModelForCausalLM, AutoTokenizer, TrainingArguments, BitsAndBytesConfig\n",
            "from peft import LoraConfig, get_peft_model, TaskType\n",
            "from transformers import Trainer, DataCollatorForLanguageModeling\n",
            f"MODEL_ID = '{base_model}'\n",
            "compute_dtype = torch.bfloat16 if GPU_PROFILE['bf16'] else torch.float16\n",
            "bnb = BitsAndBytesConfig(load_in_4bit=True, bnb_4bit_quant_type='nf4', bnb_4bit_compute_dtype=compute_dtype)\n",
            "tokenizer = AutoTokenizer.from_pretrained(MODEL_ID, trust_remote_code=False)\n",
            "tokenizer.pad_token = tokenizer.eos_token\n",
            "model = AutoModelForCausalLM.from_pretrained(MODEL_ID, quantization_config=bnb, device_map='auto', trust_remote_code=False)\n",
            f"peft_cfg = LoraConfig(task_type=TaskType.CAUSAL_LM, r={lora_rank}, lora_alpha={lora_rank * 2}, lora_dropout=0.05, target_modules=['q_proj','k_proj','v_proj','o_proj','gate_proj','up_proj','down_proj'])\n",
            "model = get_peft_model(model, peft_cfg)\n",
            "ds = load_dataset('json', data_files={'train': TRAIN_JSONL})['train']\n",
            "def fmt(b):\n",
            "    return {'text': [f'<|im_start|>user\\n{i}\\n{c}<|im_end|>\\n<|im_start|>assistant\\n{o}<|im_end|>' for i,c,o in zip(b['instruction'], b.get('input_context', ['']*len(b['instruction'])), b['output'])]}\n",
            "ds = ds.map(fmt, batched=True)\n",
            f"args = TrainingArguments(output_dir='./out', per_device_train_batch_size=GPU_PROFILE['batch_size'], gradient_accumulation_steps=GPU_PROFILE['grad_accum'], num_train_epochs={epochs}, learning_rate={learning_rate}, bf16=GPU_PROFILE['bf16'], fp16=GPU_PROFILE['fp16'], logging_steps=10, save_strategy='no')\n",
            "tokens = ds.map(lambda b: tokenizer(b['text'], truncation=True, max_length=GPU_PROFILE['max_seq']), batched=True, remove_columns=ds.column_names)\n",
            "trainer = Trainer(model=model, train_dataset=tokens, data_collator=DataCollatorForLanguageModeling(tokenizer, mlm=False), args=args)\n",
            "train_out = trainer.train()\n",
            "FINAL_LOSS = float(train_out.training_loss)\n",
        ]
        export_cell = [
            "# 4. Merge LoRA -> GGUF F16 + SHA-256 Artifact Manifest in Google Drive\n",
            "merged_dir = './merged_model'\n",
            "model.save_pretrained('./lora_adapter')\n",
            "del trainer, model\n",
            "import gc\n",
            "gc.collect(); torch.cuda.empty_cache()\n",
            "from peft import PeftModel\n",
            "base = AutoModelForCausalLM.from_pretrained(MODEL_ID, torch_dtype=torch.float16, trust_remote_code=False)\n",
            "model = PeftModel.from_pretrained(base, './lora_adapter').merge_and_unload()\n",
            "model.save_pretrained(merged_dir)\n",
            "tokenizer.save_pretrained(merged_dir)\n",
            f"artifact_name = '{expert_name}.gguf'\n",
            "artifact_path = os.path.join(WORK_DIR, artifact_name)\n",
            "import subprocess\n",
            "subprocess.run(['python', '/tmp/llama_cpp/convert_hf_to_gguf.py', './merged_model', '--outfile', artifact_path, '--outtype', 'f16'], check=True)\n",
            "h = hashlib.file_digest(open(artifact_path, 'rb'), 'sha256').hexdigest()\n",
            "manifest = {\n",
            f"    'run_id': '{run_id}', 'target': 'slm_lora_gguf', 'filename': artifact_name,\n",
            "    'sha256_hex': h, 'byte_size': os.path.getsize(artifact_path),\n",
            "    'embedding_dim': None, 'gpu_detected': gpu_name, 'final_train_loss': FINAL_LOSS,\n",
            "}\n",
            "with open(os.path.join(WORK_DIR, 'artifact_manifest.json'), 'w') as f:\n",
            "    json.dump(manifest, f, indent=2)\n",
            "print('[Xavier Studio] Done! Return to Xavier Training Studio to verify SHA-256 and benchmark.')\n",
        ]
    else:
        install_cell = [
            "# 0. Install contrastive embedding fine-tuning + ONNX export dependencies\n",
            "!pip install -q --upgrade pip\n",
            "!pip install -q torch sentence-transformers datasets accelerate optimum[onnxruntime] onnx\n",
        ]
        train_cell = [
            "# 3. Fine-tune Custom 768d Embeddings (ADR-042 ONNX compatible) on your P3 dataset\n",
            "from sentence_transformers import SentenceTransformer, InputExample, losses\n",
            "from torch.utils.data import DataLoader\n",
            f"MODEL_ID = '{base_model}'\n",
            "model = SentenceTransformer(MODEL_ID, trust_remote_code=False)\n",
            "examples = []\n",
            "with open(TRAIN_JSONL, 'r', encoding='utf-8') as f:\n",
            "    for line in f:\n",
            "        row = json.loads(line)\n",
            "        examples.append(InputExample(texts=[row['instruction'], row['output']]))\n",
            "loader = DataLoader(examples, shuffle=True, batch_size=max(4, GPU_PROFILE['batch_size'] * 2))\n",
            "loss_fn = losses.MultipleNegativesRankingLoss(model)\n",
            "if model.get_sentence_embedding_dimension() != 768: raise ValueError('Expected 768 dimensions')\n",
            "if len(examples) < 2: raise ValueError('Contrastive training requires at least two records')\n",
            "loader.collate_fn = model.smart_batching_collate\n",
            f"optimizer = torch.optim.AdamW(model.parameters(), lr={learning_rate})\n",
            "model.train()\n",
            f"for epoch in range({epochs}):\n",
            "    for features, labels in loader:\n",
            "        if len(labels) < 2: continue\n",
            "        features = [{k: v.to(model.device) for k, v in f.items()} for f in features]\n",
            "        optimizer.zero_grad()\n",
            "        loss = loss_fn(features, labels.to(model.device))\n",
            "        if not torch.isfinite(loss): raise ValueError('Non-finite loss')\n",
            "        loss.backward(); optimizer.step()\n",
            "        FINAL_LOSS = float(loss.detach().cpu())\n",
            "model.eval(); model.save('./tuned_embedder')\n",
        ]
        export_cell = [
            "# 4. Export Custom 768d Embedder to ONNX (ADR-042 ORT_DYLIB_PATH) + SHA-256 Manifest\n",
            "from optimum.onnxruntime import ORTModelForFeatureExtraction\n",
            "ort_model = ORTModelForFeatureExtraction.from_pretrained('./tuned_embedder', export=True)\n",
            "ort_model.save_pretrained('./onnx_out')\n",
            "import shutil\n",
            f"artifact_name = '{expert_name}.onnx'\n",
            "artifact_path = os.path.join(WORK_DIR, artifact_name)\n",
            "shutil.copyfile('./onnx_out/model.onnx', artifact_path)\n",
            "h = hashlib.file_digest(open(artifact_path, 'rb'), 'sha256').hexdigest()\n",
            "manifest = {\n",
            f"    'run_id': '{run_id}', 'target': 'custom_embedding_onnx', 'filename': artifact_name,\n",
            f"    'sha256_hex': h, 'byte_size': os.path.getsize(artifact_path), 'embedding_dim': {embedding_dim},\n",
            "    'gpu_detected': gpu_name, 'final_train_loss': FINAL_LOSS,\n",
            "}\n",
            "with open(os.path.join(WORK_DIR, 'artifact_manifest.json'), 'w') as f:\n",
            "    json.dump(manifest, f, indent=2)\n",
            "print('[Xavier Studio] ONNX 768d exported with SHA-256 manifest! Return to Xavier Studio to re-import.')\n",
        ]

    header_md = [
        f"# Xavier Training Studio — {expert_name} (`{target}`)\n",
        f"- **Run ID:** `{run_id}` | **Base Model:** `{base_model}`\n",
        "- **Privacy Gate:** Sanitized under Xavier **Privacy Level P3** (`0` secrets, `0` raw paths).\n",
        "- **Google AI Pro / Ultra Ready:** Auto-detects `T4`, `L4`, or `A100` and tunes precision (`bf16`/`fp16`) and batch size.\n",
        "- **ToS Compliant:** Interactive user-initiated training session writing directly to your own Google Drive.\n",
    ]

    return {
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {
            "accelerator": "GPU",
            "colab": {"name": f"xavier_{expert_name}_{run_id}.ipynb", "provenance": []},
            "kernelspec": {"display_name": "Python 3", "name": "python3"},
            "language_info": {"name": "python"},
        },
        "cells": [
            {"cell_type": "markdown", "metadata": {}, "source": header_md},
            {"cell_type": "code", "execution_count": None, "metadata": {}, "outputs": [], "source": install_cell},
            {"cell_type": "code", "execution_count": None, "metadata": {}, "outputs": [], "source": GPU_AUTODETECT_CELL},
            {"cell_type": "code", "execution_count": None, "metadata": {}, "outputs": [], "source": mount_cell},
            {"cell_type": "code", "execution_count": None, "metadata": {}, "outputs": [], "source": train_cell},
            {"cell_type": "code", "execution_count": None, "metadata": {}, "outputs": [], "source": export_cell},
        ],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Xavier Training Studio Colab Notebook Generator")
    parser.add_argument("--target", choices=["slm_lora_gguf", "custom_embedding_onnx"], required=True)
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--base-model", required=True)
    parser.add_argument("--expert-name", required=True)
    parser.add_argument("--audit-json", type=Path, required=True)
    parser.add_argument("--train-sha256", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--epochs", type=int, default=3)
    parser.add_argument("--lr", type=float, default=2e-4)
    parser.add_argument("--lora-rank", type=int, default=16)
    parser.add_argument("--embedding-dim", type=int, default=768)
    args = parser.parse_args()

    verify_p3_audit_file(args.audit_json)
    nb = build_notebook(
        target=args.target,
        train_sha256=args.train_sha256,
        run_id=args.run_id,
        base_model=args.base_model,
        expert_name=args.expert_name,
        epochs=args.epochs,
        learning_rate=args.lr,
        lora_rank=args.lora_rank,
        embedding_dim=args.embedding_dim,
    )
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(nb, indent=2, ensure_ascii=False), encoding="utf-8")
    print(json.dumps({"ok": True, "output": str(args.output), "target": args.target, "cells": len(nb["cells"])}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
