"""Archive tracked working files plus packaging additions, excluding local build/config data."""
import argparse
import hashlib
from pathlib import Path
import re
import subprocess
import sys
import tarfile

parser = argparse.ArgumentParser()
parser.add_argument('--out', type=Path, default=Path('target/dist'))
args = parser.parse_args()
root = Path(__file__).resolve().parent.parent
out = args.out.resolve()
out.mkdir(parents=True, exist_ok=True)
# 版本只在 Cargo.toml 一处声明；打包脚本不再各自手写，免得发版时漏改一处。
cargo_toml = (root / 'Cargo.toml').read_text(encoding='utf-8')
match = re.search(r'(?ms)^\[workspace\.package\]\s*$.*?^version\s*=\s*"([^"]+)"', cargo_toml)
if not match:
    raise RuntimeError('Cargo.toml 里没有 [workspace.package] version')
version = match.group(1)
# git ls-files 读的是索引，不校验工作树：移动/删除尚未提交时，索引里仍有已不存在的
# 路径。打包的是工作树，所以把缺失路径显式报出来并从清单里剔除，不要让
# 「tracked source is missing」把一个已迁出的文件当成打包失败。
tracked = subprocess.check_output(['git', 'ls-files', '-z'], cwd=root).decode('utf-8').split('\0')
missing = [name for name in tracked if name and not (root / name).is_file()]
if missing:
    print('skipping tracked paths absent from the working tree: ' + ', '.join(missing[:8])
          + (f' (+{len(missing) - 8} more)' if len(missing) > 8 else ''), file=sys.stderr)
names = {name for name in tracked if name and (root / name).is_file()}
# Explicit additions only: never scoop up an untracked user's config, key or task state.
for folder in ['packaging', 'docs', 'skills', 'models']:
    names.update(p.relative_to(root).as_posix() for p in (root / folder).rglob('*') if p.is_file() and '__pycache__' not in p.parts)
names.add('crates/saiku-dsh/src/remote/daily.rs')
# 工人回报插件由 `include_str!` 编进二进制；它必须在源码包里，否则从源码构建会失败。
names.add('runtime/saiku-report.mjs')
archive = out / f'saiku-{version}-source.tar.gz'
with tarfile.open(archive, 'w:gz') as tar:
    for name in sorted(names - {''}):
        path = root / name
        if not path.is_file():
            raise RuntimeError(f'tracked source is missing: {name}')
        info = tar.gettarinfo(str(path), arcname=f'saiku-{version}/{name}')
        info.uid = info.gid = 0
        info.uname = info.gname = ''
        info.mode = 0o755 if path.suffix == '.sh' else 0o644
        with path.open('rb') as stream:
            tar.addfile(info, stream)
sha = hashlib.sha256(archive.read_bytes()).hexdigest()
aur = out / 'saiku-aur'
aur.mkdir(exist_ok=True)
(aur / 'PKGBUILD').write_text((root / 'packaging/aur/PKGBUILD.in').read_text(encoding='utf-8').replace('@VERSION@', version).replace('@SOURCE_SHA256@', sha), encoding='utf-8', newline='\n')
(aur / '.SRCINFO').write_text((root / 'packaging/aur/.SRCINFO.in').read_text(encoding='utf-8').replace('@VERSION@', version).replace('@SOURCE_SHA256@', sha), encoding='utf-8', newline='\n')
with tarfile.open(out / f'saiku-{version}-aur.tar.gz', 'w:gz') as tar:
    tar.add(aur / 'PKGBUILD', arcname='saiku-aur/PKGBUILD')
    tar.add(aur / '.SRCINFO', arcname='saiku-aur/.SRCINFO')
aur_archive = out / f'saiku-{version}-aur.tar.gz'
aur_sha = hashlib.sha256(aur_archive.read_bytes()).hexdigest()
(out / 'SHA256SUMS-source.txt').write_text(f'{sha}  {archive.name}\n{aur_sha}  {aur_archive.name}\n', encoding='ascii')
print(f'{archive.name} sha256={sha}')

# A standalone skill lets dispatchers install it without unpacking the product source.
skill_archive = out / f'saiku-{version}-dispatch-skill.tar.gz'
with tarfile.open(skill_archive, 'w:gz') as tar:
    tar.add(root / 'skills/saiku-dispatch/SKILL.md', arcname='saiku-dispatch/SKILL.md')
    tar.add(root / 'LICENSE', arcname='saiku-dispatch/LICENSE')
skill_sha = hashlib.sha256(skill_archive.read_bytes()).hexdigest()
(out / 'SHA256SUMS-skills.txt').write_text(f'{skill_sha}  {skill_archive.name}\n', encoding='ascii')
print(f'{skill_archive.name} sha256={skill_sha}')
