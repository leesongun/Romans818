#!/usr/bin/env python3
"""Build and exercise the unmodified Shark sources, without remote services."""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
LEGACY = ROOT / "SharkSrc"
BUILD = ROOT / ".build" / "shark-reference"


def java_tools(java_home):
    home = java_home or os.environ.get("JAVA_HOME")
    if home:
        javac = str(Path(home) / "bin" / "javac")
        java = str(Path(home) / "bin" / "java")
    else:
        javac, java = shutil.which("javac"), shutil.which("java")
    for executable in (javac, java):
        if not executable:
            raise RuntimeError("A JDK is required. Set JAVA_HOME or pass --java-home.")
        try:
            result = subprocess.run(
                [executable, "-version"], capture_output=True, text=True, timeout=15
            )
        except (OSError, subprocess.TimeoutExpired) as error:
            raise RuntimeError(
                "Cannot run the JDK. Set JAVA_HOME or pass --java-home."
            ) from error
        if result.returncode:
            raise RuntimeError(
                "A working JDK is required. Set JAVA_HOME or pass --java-home.\n"
                + (result.stderr or result.stdout).strip()
            )
    return javac, java


def build_reference(java_home=None):
    """Return the offline Java command prefix, compiling only reference sources."""
    javac, java = java_tools(java_home)
    classes = BUILD / "classes"
    classes.mkdir(parents=True, exist_ok=True)
    jars = [LEGACY / "servlet-api.jar", LEGACY / "jericho-html-3.3.jar"]
    sources = [
        LEGACY / line.strip()
        for line in (LEGACY / "DotsIncredible.list").read_text().splitlines()
        if line.strip()
    ]
    sources.append(ROOT / "tools" / "reference" / "ReferenceHarness.java")
    subprocess.run(
        [javac, "--release", "8", "-d", str(classes), "-classpath",
         os.pathsep.join(str(path) for path in jars)]
        + [str(path) for path in sources],
        cwd=BUILD, check=True,
    )
    return [java, "-Djava.awt.headless=true", "-cp",
            os.pathsep.join(str(path) for path in [classes] + jars),
            "TheShark.ReferenceHarness"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--java-home", type=Path, help="JDK home directory")
    parser.add_argument("command", choices=("build", "smoke", "notations", "replay"))
    parser.add_argument("moves", nargs="*", help="Shark moves for replay, e.g. AB BA CB BC")
    args = parser.parse_args()
    if args.moves and args.command != "replay":
        parser.error("Only replay accepts moves.")

    try:
        command = build_reference(args.java_home)
        if args.command == "build":
            print(f"Reference classes: {BUILD / 'classes'}")
            return 0
        result = subprocess.run(
            command + [args.command] + args.moves,
            cwd=BUILD,
        )
        return result.returncode
    except subprocess.CalledProcessError as error:
        return error.returncode
    except (OSError, RuntimeError) as error:
        print(f"shark-reference: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
