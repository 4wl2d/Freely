#!/usr/bin/env python3
"""Fetch optional evaluation candidates at recorded revisions; verify Hub hashes."""
import argparse
import json
import re
import urllib.parse
import urllib.request
from pathlib import Path

from fetch_verified_model import fetch_verified

BASE = Path(__file__).resolve().parent

def tree(repository, revision, prefix):
    url = f'https://huggingface.co/api/models/{repository}/tree/{revision}/{prefix}?recursive=true&expand=false'
    result = []
    while url:
        with urllib.request.urlopen(url, timeout=60) as response:
            result.extend(json.load(response))
            match = re.search(r'<([^>]+)>;\s*rel="next"', response.headers.get('Link', ''))
            url = match.group(1) if match else None
    return [entry for entry in result if entry['type'] == 'file']

def fetch(repository, revision, entries, destination, strip=''):
    checked = []
    for entry in entries:
        if not entry["path"].startswith(strip):
            raise ValueError("Model file is not under the selected prefix")
        relative = entry["path"][len(strip):]
        sha256 = (entry.get("lfs") or {}).get("oid")
        url = f'https://huggingface.co/{repository}/resolve/{revision}/{urllib.parse.quote(entry["path"])}'
        digest = fetch_verified(destination, relative, url, entry["size"],
                                sha256=sha256, git_oid=entry.get("oid"))
        checked.append({'path': entry['path'], 'bytes': entry['size'], 'sha256': digest, 'url': url})
    return checked

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--engines', default='eou,whisperkit,mlx,whisper-cpp')
    args = parser.parse_args()
    info = json.loads((BASE / 'candidate-versions.json').read_text())
    versions = {row['engine']: row for row in info['models']}
    results = {}
    for engine in args.engines.split(','):
        model = versions[engine]
        repo, revision = model['repository'], model['revision']
        prefix = '320ms' if engine == 'eou' else 'openai_whisper-base.en' if engine == 'whisperkit' else ''
        entries = tree(repo, revision, prefix)
        if engine == 'eou':
            entries = [e for e in entries if e['path'].startswith(('320ms/streaming_encoder.mlmodelc/', '320ms/decoder.mlmodelc/', '320ms/joint_decision.mlmodelc/')) or e['path'] == '320ms/vocab.json']
            destination = BASE / '.cache/models/parakeet-eou-streaming/320ms'
        elif engine == 'whisperkit':
            destination = BASE / '.cache/whisperkit-models/models/argmaxinc/whisperkit-coreml/openai_whisper-base.en'
        elif engine == 'mlx':
            entries = [e for e in entries if e['path'].endswith(('.json', '.safetensors'))]
            destination = BASE / '.cache/mlx-model'
        else:
            entries = [e for e in entries if e['path'] == 'ggml-base.en.bin']
            destination = BASE / '.cache'
        if not entries:
            raise RuntimeError('Pinned candidate has no matching files: ' + engine)
        results[engine] = fetch(repo, revision, entries, destination, prefix + '/' if prefix else '')
        if engine == 'whisperkit':
            repo, revision = 'openai/whisper-base.en', '911407f4214e0e1d82085af863093ec0b66f9cd6'
            entries = [e for e in tree(repo, revision, '') if e['path'] in ['config.json', 'tokenizer.json', 'tokenizer_config.json']]
            results['whisperkit-tokenizer'] = fetch(repo, revision, entries, BASE / '.cache/whisperkit-models/models/openai/whisper-base.en')
    (BASE / 'candidate-file-checksums.json').write_text(json.dumps(results, indent=2) + '\n')
    print('All requested candidate files verified')

if __name__ == '__main__': main()
