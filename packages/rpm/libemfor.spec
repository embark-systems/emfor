# The rpm packages of libemfor, made from files that packages/libemfor.sh has
# already built and stripped (this builds nothing). The emfor rpm itself is
# made by cargo-generate-rpm, which cannot put symbolic links in a package.
%global debug_package %{nil}
%global __os_install_post %{nil}
%global _build_id_links none

Name:       libemfor
Version:    %{emfor_version}
Release:    1
Summary:    emfor client library: look up a healthy backend
License:    BSD-2-Clause
URL:        https://github.com/embark-systems/emfor

%description
libemfor reads the state store of the emfor daemon on the same host.

%package devel
Summary:    Files to build against libemfor
Requires:   libemfor = %{version}-%{release}

%description devel
The C header, the linker name and the pkg-config file of libemfor.

%install
mkdir -p %{buildroot}
cp -a %{staging}/. %{buildroot}/

%files
%dir /usr/share/licenses/libemfor
%license /usr/share/licenses/libemfor/*
/usr/lib64/libemfor.so.*

%files devel
%dir /usr/include/emfor
/usr/include/emfor/emfor.h
/usr/lib64/libemfor.so
/usr/lib64/pkgconfig/emfor.pc
