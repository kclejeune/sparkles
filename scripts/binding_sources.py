"""Resolve the source declaration paths named by P06, without building bindings.

Only the declaration forms used by Sparkles are supported. An unresolved path
fails the check. The scope excludes published declarations and JVM bytecode.
"""
from collections import defaultdict
from pathlib import Path
import re
import sys
import tomllib

SOURCES = {
    'node': ('js/engine/src', '.ts'),
    'jvm': ('jvm/sparkles-jena/src/main/kotlin', '.kt'),
}


def read_sources(root, language):
    directory, suffix = SOURCES[language]
    return [path.read_text() for path in sorted((root / directory).rglob('*' + suffix))]


def paths(value):
    """Expand alternatives and shorthand sibling methods on the same handle."""
    if value.startswith('Jena '):
        return
    prefix = []
    for item in re.split(r' / | \+ ', value.split(' (')[0]):
        if item.startswith('Jena '):
            continue
        plain = re.sub(r'\([^()]*\)', '', item)
        *owner, members = plain.split('.')
        if owner:
            prefix = owner
        for member in members.split('/'):
            path = [*prefix, member]
            if not all(part.isidentifier() for part in path):
                raise ValueError(f'unsupported binding path {value}')
            yield '.'.join(path)


# Skip comments and quoted literals when locating blocks. Keep literal values
# in parameter lists, including TypeScript string unions and Kotlin defaults.
TOKEN = re.compile(r'''//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|[{}()]''', re.S)


def block(source, start):
    opening = source[start]
    closing = {'{': '}', '(': ')'}[opening]
    depth = 0
    for token in TOKEN.finditer(source, start):
        if token[0] == opening:
            depth += 1
        elif token[0] == closing:
            depth -= 1
            if depth == 0:
                return source[start+1:token.start()], token.end()
    raise ValueError(f'unclosed binding declaration near {source[start:start+60]!r}')


def outer(source):
    """Mask nested blocks while preserving positions in the original text."""
    chunks = []
    start = 0
    for token in TOKEN.finditer(source):
        if token.start() < start or token[0] not in ('{', '('):
            continue
        _, end = block(source, token.start())
        chunks.extend((source[start:token.end()], ' ' * (end - token.end() - 1)))
        start = end - 1
    return ''.join(chunks) + source[start:]


def normalized(text):
    return re.sub(r'\s+', ' ', text.strip())


def kotlin(sources):
    declarations = defaultdict(set)
    # outer() masks annotation arguments. Use its offsets to recover the actual
    # Java names and arguments without confusing them with method parameters.
    annotation = re.compile(r'@([\w.]+)(?:\s*\( *\))?')
    method_pattern = re.compile(
        r'(?P<attributes>(?:@[\w.]+(?:\s*\( *\))?\s*)*)'
        r'(?P<method>\b(?:public |override )+(?:suspend )?fun (?:<[^>]+>\s*)?(?P<name>\w+)'
        r'\s*\( *\)(?:\s*:\s*(?P<result>[^={\n}]+))?)'
    )
    for source in sources:
        for match in re.finditer(r'(?m)^public (?:open )?(class|object|interface) (\w+)[^{}]*?\{', outer(source)):
            owner = match[2]
            body, _ = block(source, match.end()-1)
            scopes = [(match[1], body)]
            for companion in re.finditer(r'(?m)^\s*(?:public )?companion object(?:\s+(\w+))?\s*\{', outer(body)):
                scopes.append(('companion ' + (companion[1] or 'Companion'), block(body, companion.end()-1)[0]))
            for kind, scope in scopes:
                flat = outer(scope)
                for method in method_pattern.finditer(flat):
                    interop = []
                    for attr in annotation.finditer(flat, *method.span('attributes')):
                        label = attr[1].removeprefix('kotlin.jvm.')
                        if label.startswith('Jvm') or label == 'Throws':
                            interop.append((label, scope[attr.end(1):attr.end()].strip()))
                    name = owner, method['name']
                    signature = normalized(scope[method.start('method'):method.end()])
                    result = (method['result'] or '').strip()
                    declarations[name].add((kind, tuple(sorted(interop)), signature, result))

    def resolve(path):
        owner, *members = path.split('.')
        result = set()
        for depth, member in enumerate(members):
            # The APIs returned by Jena Graph and PrefixMap belong to Jena.
            if (owner, member) in {('Graph', 'clear'), ('Graph', 'find'), ('PrefixMap', 'add'), ('PrefixMap', 'delete')}:
                continue
            # An intermediate handle is a value. Its companion cannot supply
            # a missing instance member or redirect the next lookup.
            methods = declarations[owner, member]
            if depth:
                methods = {m for m in methods if not m[0].startswith('companion ')}
            if not methods:
                return set()
            result.update((owner, signature) for signature in methods)
            if depth + 1 < len(members):
                targets = {m[3] for m in methods}
                if len(targets) != 1:
                    raise ValueError(f'ambiguous Kotlin handle return type for {path}')
                owner, = targets
        return result

    return resolve


def typescript(sources):
    declarations = defaultdict(set)
    parents = {}
    helpers = {}
    admin = {}
    getters = {}
    # Match methods and fields on the class itself, then walk only the returned
    # object or the Administration handle selected by each accessor.
    member_pattern = re.compile(
        r'(?m)^[ \t]*(?:(?:public|async|static|get|readonly) )*(\w+)(?:<[^>\n]+>)?'
        r'\s*(?:\( *\)(?:\s*:[^{;]+)?|:\s*[^;\n]+;)'
    )
    property_pattern = re.compile(
        r'(?m)^[ \t]*(?:async )?(\w+)\s*(?::\s*(?:async\s+)?(?:<[^>]+>\s*)?'
        r'(?:((?:querySetting|setting)(?:<\w+>)?)\s*)?)?(\{|\( *\))'
    )
    for source in sources:
        top = outer(source)
        for match in re.finditer(r'(?m)^export (?:async )?function (\w+)\s*\( *\)(?:\s*:[^{]+)?', top):
            declarations[match[1]].add(normalized(source[match.start():match.end()]))
        for match in re.finditer(r'(?m)^((?:export |abstract )*)class (\w+)(?: extends (\w+))?[^{}]*\{', top):
            owner = match[2]
            if 'export' not in match[1] and owner != 'Queryable':
                continue
            if match[3]:
                parents[owner] = match[3]
            body, _ = block(source, match.end()-1)
            if owner == 'Administration':
                for member in re.finditer(r'\bthis\.(\w+)\s*=\s*\{', body):
                    admin[member[1]] = block(body, member.end()-1)[0]
                for key, pattern in {
                    'index': r'const index = [^\n]+=> \(\{',
                    'setting': r'const setting = [^\n]+=> \(\{',
                    'querySetting': r'function querySetting<[^{}]+\{\s*return \{',
                }.items():
                    found = re.search(pattern, source)
                    if found:
                        helpers[key] = block(source, found.end()-1)[0]
            for member in member_pattern.finditer(outer(body)):
                key = owner + '.' + member[1]
                declarations[key].add(normalized(body[member.start():member.end()]))
                if member[0].rstrip().endswith(';'):
                    continue
                start = body.find('{', member.end())
                if start >= 0:
                    getters[key] = block(body, start)[0]

    def members(prefix, body):
        flat = outer(body)
        if '...index(' in flat and 'index' in helpers:
            members(prefix, helpers['index'])
        for item in property_pattern.finditer(flat):
            key = prefix + '.' + item[1]
            if item[3] == '{':
                members(key, block(body, item.end()-1)[0])
            elif item[2]:
                helper = item[2].split('<')[0]
                if helper in helpers:
                    members(key, helpers[helper])
            declarations[key].add(normalized(body[item.start():item.end()]))

    for key, getter in getters.items():
        if not key.startswith(('Dataset.', 'Catalog.')):
            continue
        flat = outer(getter)
        delegate = re.search(r'\breturn this\.administration\.(\w+);', flat)
        if delegate and delegate[1] in admin:
            members(key, admin[delegate[1]])
        returned = re.search(r'\breturn\s*\{', flat)
        if returned:
            obj = block(getter, returned.end()-1)[0]
            if '...admin,' in obj and 'this.administration.algorithms;' in flat and 'algorithms' in admin:
                members(key, admin['algorithms'])
            members(key, obj)

    def resolve(path):
        parts = path.split('.')
        if len(parts) == 1:
            return declarations[path]
        result = set()
        for depth in range(2, len(parts)+1):
            key = '.'.join(parts[:depth])
            if key not in declarations and parts[0] in parents:
                key = '.'.join([parents[parts[0]], *parts[1:depth]])
            if not declarations[key]:
                return set()
            result.update((key, signature) for signature in declarations[key])
        return result

    return resolve


def signatures(language, sources, names):
    if not any(text.strip() for text in sources):
        raise ValueError(f'no {language} binding sources in {SOURCES[language][0]}')
    clean = [TOKEN.sub(lambda m: ' ' if m[0].startswith('/') else m[0], text) for text in sources]
    resolve = (kotlin if language == 'jvm' else typescript)(clean)
    return {name: resolve(name) for name in names}


def contract(language, sources, bindings):
    names = {name for row in bindings.values() if not row[language].startswith(('skip:', 'planned:'))
             for name in paths(row[language])}
    return signatures(language, sources, names)


def main():
    root = Path(__file__).resolve().parents[1]
    bindings = tomllib.loads((root / 'crates/sparkles/bindings.toml').read_text())
    missing = []
    for language in SOURCES:
        resolved = contract(language, read_sources(root, language), bindings)
        missing.extend(f'{language}: {name} is not declared on its owner' for name, sig in resolved.items() if not sig)
    if missing:
        sys.exit('\n'.join(sorted(missing)))


if __name__ == '__main__':
    main()
