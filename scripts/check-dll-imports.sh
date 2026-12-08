#!/bin/sh
# Fails when a Windows executable imports a MinGW runtime DLL that a stock Windows does not have.
set -eu

[ "$#" -gt 0 ] || {
	echo "usage: scripts/check-dll-imports.sh <exe>..." >&2
	exit 2
}

status=0
for exe in "$@"; do
	headers=$(x86_64-w64-mingw32-objdump -p "${exe}")
	dlls=$(printf '%s\n' "${headers}" | sed -n 's/^[[:space:]]*DLL Name: //p')
	[ -n "${dlls}" ] || {
		echo "fail: ${exe} lists no imports" >&2
		exit 1
	}
	for dll in ${dlls}; do
		echo "${exe}: ${dll}"
		case "$(printf '%s' "${dll}" | tr '[:upper:]' '[:lower:]')" in
		libstdc++* | libgcc* | libwinpthread*)
			echo "fail: ${exe} imports ${dll}" >&2
			status=1
			;;
		*) ;;
		esac
	done
done
exit "${status}"
