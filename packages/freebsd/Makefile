PORTNAME=	emfor
DISTVERSIONPREFIX=	v
DISTVERSION=	0.8.1
CATEGORIES=	net-mgmt

MAINTAINER=	vanilla@FreeBSD.org
COMMENT=	Health-check daemon that publishes healthy backends in a local store
WWW=		https://embark.systems/emfor \
		https://github.com/embark-systems/emfor

LICENSE=	BSD2CLAUSE
LICENSE_FILE=	${WRKSRC}/LICENSE

USES=		cargo python:build
USE_GITHUB=	yes
GH_ACCOUNT=	embark-systems

# The repository root is a workspace: build and install only the daemon and
# emfor-check. EMFOR_PREFIX makes ${PREFIX}/etc/emfor/emfor.toml the
# default config path of emfor server, emfor check-config and emfor status.
CARGO_BUILD_ARGS=	--package emfor-daemon --package emfor-check
CARGO_INSTALL_PATH=	crates/emfor-daemon crates/emfor-check
CARGO_ENV+=	EMFOR_PREFIX=${PREFIX}

# Add both to ports/UIDs and ports/GIDs (or pick free ids) before building.
USERS=		emfor
GROUPS=		emfor

# files/emfor.in is the rc.d script; USE_RC_SUBR fills in %%PREFIX%%.
USE_RC_SUBR=	emfor

# The store goes in /var/db/emfor, where FreeBSD keeps daemon state. The
# daemon and the clients default to /var/lib/emfor/state.mdb, so the sample
# config sets [store] path, and applications set EMFOR_STORE (README.md).
PLIST_FILES=	bin/emfor \
		bin/emfor-check \
		%%DATADIR%%/THIRD-PARTY \
		"@sample etc/emfor/emfor.toml.sample" \
		"@dir(root,wheel,0755) etc/emfor/conf.d" \
		"@dir(emfor,emfor,0755) /var/db/emfor"

# The license notices of the third-party code linked into the two programs
# (crates and the C code they bundle), written from the vendored crates by the
# release's own script. The Rust standard library's notices are left to
# lang/rust.
post-build:
	cd ${WRKSRC} && ${SETENVI} ${WRK_ENV} ${MAKE_ENV} ${CARGO_ENV} \
		${PYTHON_CMD} tools/third-party-notices.py --no-rust-std --out ${WRKDIR}/notices

# The sample config comes from the source's examples/, with the store path
# changed to /var/db/emfor.
post-install:
	${MKDIR} ${STAGEDIR}${PREFIX}/etc/emfor/conf.d ${STAGEDIR}/var/db/emfor
	${SED} -e 's|/var/lib/emfor/|/var/db/emfor/|' \
		${WRKSRC}/examples/emfor.toml > ${WRKDIR}/emfor.toml.sample
	${INSTALL_DATA} ${WRKDIR}/emfor.toml.sample \
		${STAGEDIR}${PREFIX}/etc/emfor/emfor.toml.sample
	${MKDIR} ${STAGEDIR}${DATADIR}
	${INSTALL_DATA} ${WRKDIR}/notices/THIRD-PARTY ${STAGEDIR}${DATADIR}

.include <bsd.port.mk>
