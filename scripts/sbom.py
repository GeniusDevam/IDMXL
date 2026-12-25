"""Resolved dependency inventory and collected notices; public release still needs an audit."""
import argparse
import datetime
import hashlib
import json
from pathlib import Path
import re
import subprocess
import uuid

ROOT=Path(__file__).resolve().parents[1]

def metadata(cargo,manifest):
    result=subprocess.run([cargo,"metadata","--locked","--offline","--format-version","1","--filter-platform","x86_64-pc-windows-msvc","--manifest-path",str(manifest)],capture_output=True,text=True,encoding="utf-8",check=True)
    return json.loads(result.stdout)

def main():
    parser=argparse.ArgumentParser();parser.add_argument("--cargo",default="cargo");parser.add_argument("--engine",type=Path,required=True);parser.add_argument("--output",type=Path,required=True);parser.add_argument("--notices",type=Path);args=parser.parse_args()
    out=args.output;out.mkdir(parents=True,exist_ok=True)
    notices=out / "notices";notices.mkdir(exist_ok=True)
    components={};graphs=[];missing=[];texts={}
    def notice_files(ref,folder,explicit=None):
        candidates=[]
        if explicit:candidates.append(folder / explicit)
        if folder.is_dir():
            candidates.extend(p for p in folder.iterdir() if p.is_file() and re.match(r"(?i)^(licen[sc]e|copying|notice)(\.|-|$)",p.name))
        candidates=list(dict.fromkeys(p for p in candidates if p.is_file()))
        if not candidates:missing.append(ref)
        for file in candidates:
            name=hashlib.sha256(ref.encode()).hexdigest()[:16]+"-"+file.name
            (notices / name).write_bytes(file.read_bytes())
            keep(ref,file)
    def keep(ref,file):
        # Many packages share one text: ship it once, under every name it covers.
        text="\n".join(line.rstrip() for line in file.read_text(encoding="utf-8",errors="replace").lstrip("\ufeff").splitlines()).strip()
        if text:texts.setdefault(text,set()).add(ref)
    embedded={"curl-sys":"curl/COPYING","libnghttp2-sys":"nghttp2/COPYING","libz-sys":"src/zlib/LICENSE"}
    for manifest in [ROOT / "Cargo.toml",ROOT / "apps/desktop/src-tauri/Cargo.toml"]:
        data=metadata(args.cargo,manifest);ids={}
        for package in data["packages"]:
            if package["source"] is None:continue
            ref=f"pkg:cargo/{package['name']}@{package['version']}";ids[package["id"]]=ref
            component={"type":"library","bom-ref":ref,"name":package["name"],"version":package["version"],"purl":ref,
                       "properties":[{"name":"idmxl:inventory-scope","value":"resolved Windows graph; includes build and test dependencies"}]}
            if package.get("license"):component["licenses"]=[{"expression":package["license"]}]
            components[ref]=component
            notice_files(ref,Path(package["manifest_path"]).parent,package.get("license_file"))
            if package["name"] in embedded:keep(f"{ref} (included library)",Path(package["manifest_path"]).parent / embedded[package["name"]])
        for node in data["resolve"]["nodes"]:
            if node["id"] in ids:graphs.append({"ref":ids[node["id"]],"dependsOn":sorted({ids[n] for n in node["dependencies"] if n in ids})})
    frontend=ROOT / "apps/desktop"
    lock=json.loads((frontend / "package-lock.json").read_text())
    for path,package in lock["packages"].items():
        if not path:continue
        name=package.get("name") or path.split("node_modules/")[-1]
        ref=f"pkg:npm/{name.replace('@','%40')}@{package['version']}"
        component={"type":"library","bom-ref":ref,"name":name,"version":package["version"],"purl":ref,
                   "scope":"optional" if package.get("dev") else "required"}
        license=package.get("license")
        if license:component["licenses"]=[{"expression":license}]
        if package.get("integrity"):component["properties"]=[{"name":"npm:integrity","value":package["integrity"]}]
        components[ref]=component;notice_files(ref,frontend / path)
        if package.get("dev"):
            for names in texts.values():names.discard(ref)
    # These native libraries are embedded by the cargo *-sys crates and need their own review.
    doctor=json.loads(subprocess.run([str(args.engine),"doctor"],capture_output=True,text=True,check=True).stdout)
    native=[("libcurl",doctor["libcurl"],"curl"),("nghttp2",doctor["nghttp2"],"MIT"),("SQLite",doctor["sqlite"],"blessing"),("zlib",doctor["zlib"],"Zlib")]
    for name,version,license in native:
        ref=f"native:{name}@{version}"
        components[ref]={"type":"library","bom-ref":ref,"name":name,"version":version,"licenses":[{"expression":license}],
                         "properties":[{"name":"idmxl:verification","value":"Reported by the linked engine binary; embedded native notices still require review"}]}
    media=ROOT / "apps/desktop/src-tauri/media"
    for name in ("ffmpeg", "ffprobe"):
        binary=media / (name+".exe")
        if not binary.is_file():
            raise RuntimeError("Stage the exact shipped media helpers before producing a release inventory")
        ref=f"media:{name}@9.0.2"
        components[ref]={"type":"application","bom-ref":ref,"name":name,"version":"9.0.2",
                         "licenses":[{"expression":"LGPL-2.1-or-later"}],
                         "hashes":[{"alg":"SHA-256","content":hashlib.sha256(binary.read_bytes()).hexdigest()}],
                         "properties":[{"name":"idmxl:inventory-scope","value":"Exact staged Windows x64 helper; stream-copy build with AAC decoder, no network or encoders"}],
                         "externalReferences":[{"type":"distribution","url":"https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz"}]}
    notice_files("media:FFmpeg@9.0.2",media)
    torrent=ROOT / "apps/desktop/src-tauri/torrent"
    if (torrent / "idmxl-torrent.exe").is_file():
        runtime=json.loads(subprocess.run([str(ROOT/".local/torrent-build/Scripts/python.exe"),"-c","import json,sys,ssl,sqlite3,libtorrent;print(json.dumps({'python':sys.version.split()[0],'openssl':ssl.OPENSSL_VERSION.split()[1],'sqlite':sqlite3.sqlite_version,'libtorrent':libtorrent.version}))"],capture_output=True,text=True,check=True).stdout)
        for name,version,license,binary in [("libtorrent",runtime["libtorrent"],"BSD-3-Clause",next((torrent/"_internal/libtorrent").glob("*.pyd"))),("CPython",runtime["python"],"PSF-2.0",next((torrent/"_internal").glob("python3*.dll"))),("OpenSSL",runtime["openssl"],"Apache-2.0",torrent/"_internal/libcrypto-3-x64.dll"),("SQLite-torrent",runtime["sqlite"],"blessing",torrent/"_internal/sqlite3.dll")]:
            ref=f"torrent:{name}@{version}"
            components[ref]={"type":"library","bom-ref":ref,"name":name,"version":version,"licenses":[{"expression":license}],"hashes":[{"alg":"SHA-256","content":hashlib.sha256(binary.read_bytes()).hexdigest()}],"properties":[{"name":"idmxl:inventory-scope","value":"Bundled torrent worker; versions queried from its pinned build environment"}]}
        ref="torrent:worker@0.2.0"
        components[ref]={"type":"application","bom-ref":ref,"name":"IDMXL torrent worker","version":"0.2.0","hashes":[{"alg":"SHA-256","content":hashlib.sha256((torrent/"idmxl-torrent.exe").read_bytes()).hexdigest()}],"licenses":[{"license":{"name":"PyInstaller bootloader GPL terms with its distribution exception; application source terms are separate"}}]}
        for file in (torrent/"notices").glob("*.txt"):
            (notices/("torrent-"+file.name)).write_bytes(file.read_bytes())
    for name,version in [("NSIS","3.13"),("nsis-tauri-utils","0.5.3")]:
        ref=f"installer:{name}@{version}"
        components[ref]={"type":"application","bom-ref":ref,"name":name,"version":version,
                         "properties":[{"name":"idmxl:inventory-scope","value":"Observed Windows bundler tools; verify these pins when upgrading Tauri CLI"}]}
    for name,scope in [("Microsoft Visual C runtime","Statically linked by static_vcruntime; compiler-runtime terms need review"),("Microsoft Windows UCRT","Windows platform prerequisite"),("Microsoft Edge WebView2 Runtime","External runtime prerequisite; installed version varies by machine")]:
        ref="platform:"+name.replace(" ","-")
        components[ref]={"type":"framework","bom-ref":ref,"name":name,"properties":[{"name":"idmxl:inventory-scope","value":scope}]}
    merged={}
    for graph in graphs:merged.setdefault(graph["ref"],set()).update(graph["dependsOn"])
    bom={"bomFormat":"CycloneDX","specVersion":"1.6","serialNumber":"urn:uuid:"+str(uuid.uuid4()),"version":1,
         "metadata":{"timestamp":datetime.datetime.now(datetime.timezone.utc).isoformat(),"component":{"type":"application","name":"IDMXL","version":doctor["version"]},
                     "properties":[{"name":"idmxl:release-status","value":"Development inventory; not a completed redistribution audit. Native versions require build review; OS/WebView2/NSIS terms are separate."}]},
         "components":sorted(components.values(),key=lambda n:n["bom-ref"]),"dependencies":[{"ref":ref,"dependsOn":sorted(deps)} for ref,deps in sorted(merged.items())]}
    (out / "sbom.cdx.json").write_text(json.dumps(bom,indent=2),encoding="utf-8")
    (out / "NOTICE-REVIEW.md").write_text("# Notice review required\n\nThis inventory includes build/test dependencies as well as runtime dependencies. Collected texts do not select a product licence or replace a distribution audit. Review embedded native sources, static-link obligations, compiler runtime, WebView2 and installer materials before distribution.\n\nPackages without a root notice file:\n\n"+"\n".join("- "+n for n in sorted(set(missing))),encoding="utf-8")
    if args.notices:
        shipped=[c for c in components.values() if c["bom-ref"].startswith(("pkg:cargo/","native:")) or c["bom-ref"].startswith("pkg:npm/") and c.get("scope")!="optional"]
        lines=["IDMXL uses the third-party software listed here, under the licences shown.",
               "The media tools and the torrent worker keep their own notices in the media and torrent\\notices folders.",""]
        for component in sorted(shipped,key=lambda n:n["bom-ref"]):
            license=" ".join(l.get("expression") or l["license"]["name"] for l in component.get("licenses",[])) or "see text"
            lines.append(f"{component['name']} {component['version']}: {license}")
        for text,names in sorted(texts.items(),key=lambda item:sorted(item[1])[:1]):
            if names:lines+=["","="*78,"Applies to: "+", ".join(sorted(names)),"="*78,"",text]
        args.notices.write_text("\n".join(lines)+"\n",encoding="utf-8",newline="\n")
    print(json.dumps({"components":len(components),"notice_files":len(list(notices.iterdir())),"missing_root_notice":len(set(missing)),"output":str(out)}))

if __name__=="__main__":main()
