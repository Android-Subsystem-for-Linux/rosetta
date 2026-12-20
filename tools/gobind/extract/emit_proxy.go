package main

import (
	"cmp"
	"fmt"
	"slices"
	"strings"

	irpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/gobind"
)

func (e *bridgeEmitter) emitProxies() {
	for pkgIdx, pkg := range e.mod.Packages {
		for _, iface := range pkg.Interfaces {
			if !iface.UsedKotlinToGo {
				continue
			}
			e.emitProxy(pkgIdx, pkg.GoImportPath, iface)
		}
	}
}

func (e *bridgeEmitter) emitProxy(pkgIdx int, pkgPath string, iface *irpb.Interface) {
	e.stdImports["runtime"] = true
	proxyName := fmt.Sprintf("gobindProxy_%d_%s", pkgIdx, iface.GoName)
	ifaceType := e.pkgAlias(pkgPath) + "." + iface.GoName

	fmt.Fprintf(&e.body, "type %s struct {\n\thandle int64\n}\n\n", proxyName)
	fmt.Fprintf(&e.body, "var _ %s = (*%s)(nil)\n\n", ifaceType, proxyName)
	fmt.Fprintf(&e.body, "func newGobindProxy_%d_%s(h int64) *%s {\n", pkgIdx, iface.GoName, proxyName)
	fmt.Fprintf(&e.body, "\tp := &%s{handle: h}\n", proxyName)
	e.body.WriteString("\truntime.AddCleanup(p, gobindDropKotlinHandle, h)\n")
	e.body.WriteString("\treturn p\n}\n\n")

	methods := e.flattenInterfaceMethods(typeKey{importPath: pkgPath, name: iface.GoName})
	for _, m := range methods {
		if m.HasContext {
			e.emitProxyAsyncMethod(proxyName, m)
		} else {
			e.emitProxySyncMethod(proxyName, m)
		}
	}
}

func (e *bridgeEmitter) flattenInterfaceMethods(root typeKey) []*irpb.Function {
	seenMethod := map[string]bool{}
	visitedIface := map[typeKey]bool{}
	var methods []*irpb.Function

	var walk func(key typeKey)
	walk = func(key typeKey) {
		if visitedIface[key] {
			return
		}
		visitedIface[key] = true
		iface, ok := e.ifaces[key]
		if !ok {
			return
		}
		for _, m := range iface.Methods {
			if !seenMethod[m.GoName] {
				seenMethod[m.GoName] = true
				methods = append(methods, m)
			}
		}
		for _, emb := range iface.Embedded {
			walk(typeKey{importPath: emb.GoImportPath, name: emb.GoName})
		}
	}
	walk(root)
	slices.SortFunc(methods, func(a, b *irpb.Function) int {
		return cmp.Compare(a.GoName, b.GoName)
	})
	return methods
}

func (e *bridgeEmitter) emitProxyMethodSig(proxyName string, m *irpb.Function) {
	var params []string
	if m.HasContext {
		e.stdImports["context"] = true
		params = append(params, "_ctx context.Context")
	}
	for i, p := range m.Params {
		params = append(params, fmt.Sprintf("_p%d %s", i, e.goTypeExpr(p.Type)))
	}

	var ret string
	switch {
	case m.ReturnType == nil && !m.ReturnsError:
		ret = ""
	case m.ReturnType == nil && m.ReturnsError:
		ret = " error"
	case m.ReturnType != nil && !m.ReturnsError:
		ret = " " + e.goTypeExpr(m.ReturnType)
	default:
		ret = fmt.Sprintf(" (%s, error)", e.goTypeExpr(m.ReturnType))
	}
	fmt.Fprintf(&e.body, "func (_p *%s) %s(%s)%s {\n", proxyName, m.GoName, strings.Join(params, ", "), ret)
}

func (e *bridgeEmitter) emitProxyEncodeParams(m *irpb.Function) string {
	for i, p := range m.Params {
		switch p.Type.Kind.(type) {
		case *irpb.TypeRef_Handle, *irpb.TypeRef_Iface:
			fmt.Fprintf(&e.body, "\tif _p%d == nil {\n", i)
			if m.ReturnsError {
				e.stdImports["errors"] = true
				e.emitProxyErrReturn(m, `errors.New("gobind: nil handle argument")`, "\t\t")
			} else {
				e.body.WriteString("\t\tpanic(\"gobind: nil handle argument\")\n")
			}
			e.body.WriteString("\t}\n")
		}
	}
	if len(m.Params) == 0 {
		return "nil"
	}
	e.body.WriteString("\tvar _w gobindWriter\n")
	for i, p := range m.Params {
		e.emitWireWrite("&_w", fmt.Sprintf("_p%d", i), p.Type)
	}
	return "_w.buf"
}

func (e *bridgeEmitter) emitProxySyncMethod(proxyName string, m *irpb.Function) {
	e.emitProxyMethodSig(proxyName, m)
	argsExpr := e.emitProxyEncodeParams(m)

	switch {
	case m.ReturnType == nil && !m.ReturnsError:
		fmt.Fprintf(&e.body, "\t_, _, _ = gobindInvokeKotlinSync(%d, _p.handle, %s)\n", m.MethodId, argsExpr)
		e.body.WriteString("\truntime.KeepAlive(_p)\n}\n\n")
		return
	case m.ReturnType == nil && m.ReturnsError:
		e.stdImports["errors"] = true
		fmt.Fprintf(&e.body, "\t_status, _, _data := gobindInvokeKotlinSync(%d, _p.handle, %s)\n", m.MethodId, argsExpr)
		e.body.WriteString("\truntime.KeepAlive(_p)\n")
		e.body.WriteString("\tif _status != gobindStatusOK {\n")
		e.body.WriteString("\t\t_msg := string(_data)\n\t\tif _msg == \"\" {\n\t\t\t_msg = \"kotlin callback failed\"\n\t\t}\n")
		e.body.WriteString("\t\treturn errors.New(_msg)\n\t}\n\treturn nil\n}\n\n")
		return
	}

	switch {
	case isScalarType(m.ReturnType) && m.ReturnsError:
		fmt.Fprintf(&e.body, "\t_status, _scalar, _data := gobindInvokeKotlinSync(%d, _p.handle, %s)\n", m.MethodId, argsExpr)
	case isScalarType(m.ReturnType):
		fmt.Fprintf(&e.body, "\t_status, _scalar, _ := gobindInvokeKotlinSync(%d, _p.handle, %s)\n", m.MethodId, argsExpr)
	default:
		fmt.Fprintf(&e.body, "\t_status, _, _data := gobindInvokeKotlinSync(%d, _p.handle, %s)\n", m.MethodId, argsExpr)
	}
	e.body.WriteString("\truntime.KeepAlive(_p)\n")
	e.body.WriteString("\tif _status != gobindStatusOK {\n")
	if m.ReturnsError {
		e.stdImports["errors"] = true
		e.body.WriteString("\t\t_msg := string(_data)\n\t\tif _msg == \"\" {\n\t\t\t_msg = \"kotlin callback failed\"\n\t\t}\n")
		e.emitProxyErrReturn(m, "errors.New(_msg)", "\t\t")
	} else {
		e.emitProxyZeroReturn(m.ReturnType, "\t\t")
	}
	e.body.WriteString("\t}\n")
	e.emitProxySyncDecodeReturn(m)
	e.body.WriteString("}\n\n")
}

func (e *bridgeEmitter) emitProxySyncDecodeReturn(m *irpb.Function) {
	switch k := m.ReturnType.Kind.(type) {
	case *irpb.TypeRef_Primitive:
		switch k.Primitive {
		case irpb.Primitive_BOOL:
			e.emitProxyValReturn(m, "_scalar != 0", "\t")
		case irpb.Primitive_INT32:
			e.emitProxyValReturn(m, "int32(_scalar)", "\t")
		case irpb.Primitive_UINT32:
			e.emitProxyValReturn(m, "uint32(_scalar)", "\t")
		case irpb.Primitive_INT64:
			e.emitProxyValReturn(m, "_scalar", "\t")
		case irpb.Primitive_UINT64:
			e.emitProxyValReturn(m, "uint64(_scalar)", "\t")
		case irpb.Primitive_FLOAT32:
			e.stdImports["math"] = true
			e.emitProxyValReturn(m, "math.Float32frombits(uint32(_scalar))", "\t")
		case irpb.Primitive_FLOAT64:
			e.stdImports["math"] = true
			e.emitProxyValReturn(m, "math.Float64frombits(uint64(_scalar))", "\t")
		case irpb.Primitive_STRING:
			e.emitProxyValReturn(m, "string(_data)", "\t")
		case irpb.Primitive_BYTES:
			e.emitProxyValReturn(m, "gobindNonNilBytes(_data)", "\t")
		}
	case *irpb.TypeRef_Record:
		e.body.WriteString("\t_r := gobindReader{buf: _data}\n")
		fmt.Fprintf(&e.body, "\t_val, _err := gobindReadRecord_%s(&_r)\n", e.recordSuffix(k.Record))
		e.body.WriteString("\tif _err != nil {\n")
		e.emitProxyFailReturn(m, "_err", "\t\t")
		e.body.WriteString("\t}\n")
		e.emitProxyValReturn(m, "_val", "\t")
	case *irpb.TypeRef_Handle:
		e.body.WriteString("\t_h := _scalar\n")
		e.emitProxyTakeHandle(m, k.Handle, "\t")
	case *irpb.TypeRef_Iface:
		e.body.WriteString("\t_h := _scalar\n")
		e.emitProxyWrapIface(m, k.Iface, "\t")
	}
}

func (e *bridgeEmitter) emitProxyAsyncMethod(proxyName string, m *irpb.Function) {
	e.stdImports["context"] = true
	e.stdImports["errors"] = true
	e.emitProxyMethodSig(proxyName, m)
	argsExpr := e.emitProxyEncodeParams(m)

	e.body.WriteString("\t_cbID, _ch := gobindRegisterCb()\n")
	fmt.Fprintf(&e.body, "\tif _err := gobindInvokeKotlinAsync(_cbID, %d, _p.handle, %s); _err != nil {\n", m.MethodId, argsExpr)
	e.body.WriteString("\t\truntime.KeepAlive(_p)\n")
	e.body.WriteString("\t\tgobindRemoveCb(_cbID)\n")
	e.emitProxyErrReturn(m, "_err", "\t\t")
	e.body.WriteString("\t}\n")
	e.body.WriteString("\truntime.KeepAlive(_p)\n")
	e.body.WriteString("\tvar _res gobindCbResult\n")
	e.body.WriteString("\tselect {\n")
	e.body.WriteString("\tcase _res = <-_ch:\n")
	e.body.WriteString("\tcase <-_ctx.Done():\n")
	e.body.WriteString("\t\tgobindCancelKotlin(_cbID)\n")
	e.body.WriteString("\t\t_res = <-_ch\n")
	e.body.WriteString("\t}\n")
	e.body.WriteString("\tswitch _res.status {\n")
	e.body.WriteString("\tcase gobindStatusOK:\n")
	e.emitProxyAsyncDecodeReturn(m)
	e.body.WriteString("\tcase gobindStatusCanceled:\n")
	e.body.WriteString("\t\tif _ctx.Err() != nil {\n")
	e.emitProxyErrReturn(m, "_ctx.Err()", "\t\t\t")
	e.body.WriteString("\t\t}\n")
	e.emitProxyErrReturn(m, "context.Canceled", "\t\t")
	e.body.WriteString("\tdefault:\n")
	e.body.WriteString("\t\t_msg := string(_res.data)\n\t\tif _msg == \"\" {\n\t\t\t_msg = \"kotlin callback failed\"\n\t\t}\n")
	e.emitProxyErrReturn(m, "errors.New(_msg)", "\t\t")
	e.body.WriteString("\t}\n}\n\n")
}

func (e *bridgeEmitter) emitProxyAsyncDecodeReturn(m *irpb.Function) {
	if m.ReturnType == nil {
		e.body.WriteString("\t\treturn nil\n")
		return
	}
	e.body.WriteString("\t\t_r := gobindReader{buf: _res.data}\n")
	switch k := m.ReturnType.Kind.(type) {
	case *irpb.TypeRef_Handle:
		e.body.WriteString("\t\t_h, _err := _r.readInt64()\n")
		e.body.WriteString("\t\tif _err != nil {\n\t\t\treturn nil, _err\n\t\t}\n")
		e.emitProxyTakeHandle(m, k.Handle, "\t\t")
	case *irpb.TypeRef_Iface:
		e.body.WriteString("\t\t_h, _err := _r.readInt64()\n")
		e.body.WriteString("\t\tif _err != nil {\n\t\t\treturn nil, _err\n\t\t}\n")
		e.emitProxyWrapIface(m, k.Iface, "\t\t")
	default:
		fmt.Fprintf(&e.body, "\t\t_val, _err := %s\n", e.wireReadExpr("&_r", m.ReturnType))
		e.body.WriteString("\t\tif _err != nil {\n")
		e.emitProxyErrReturn(m, "_err", "\t\t\t")
		e.body.WriteString("\t\t}\n")
		e.body.WriteString("\t\treturn _val, nil\n")
	}
}

func (e *bridgeEmitter) emitProxyTakeHandle(m *irpb.Function, tn *irpb.TypeName, indent string) {
	fmt.Fprintf(&e.body, "%s_raw, _ok := gobindTakeHandle(_h)\n", indent)
	fmt.Fprintf(&e.body, "%sif !_ok {\n", indent)
	e.emitProxyFailReturn(m, `errors.New("gobind: invalid handle returned from kotlin")`, indent+"\t")
	fmt.Fprintf(&e.body, "%s}\n", indent)
	fmt.Fprintf(&e.body, "%s_val, _tok := _raw.(*%s.%s)\n", indent, e.pkgAlias(tn.GoImportPath), tn.GoName)
	fmt.Fprintf(&e.body, "%sif !_tok {\n", indent)
	e.emitProxyFailReturn(m, `errors.New("gobind: handle type mismatch returned from kotlin")`, indent+"\t")
	fmt.Fprintf(&e.body, "%s}\n", indent)
	e.emitProxyValReturn(m, "_val", indent)
}

func (e *bridgeEmitter) emitProxyWrapIface(m *irpb.Function, tn *irpb.TypeName, indent string) {
	fmt.Fprintf(&e.body, "%sif _h == 0 {\n", indent)
	e.emitProxyFailReturn(m, `errors.New("gobind: nil interface handle returned from kotlin")`, indent+"\t")
	fmt.Fprintf(&e.body, "%s}\n", indent)
	e.emitProxyValReturn(m, e.proxyCtor(tn)+"(_h)", indent)
}

func (e *bridgeEmitter) emitProxyErrReturn(m *irpb.Function, errExpr, indent string) {
	if m.ReturnType == nil {
		fmt.Fprintf(&e.body, "%sreturn %s\n", indent, errExpr)
		return
	}
	fmt.Fprintf(&e.body, "%svar _zero %s\n", indent, e.goTypeExpr(m.ReturnType))
	fmt.Fprintf(&e.body, "%sreturn _zero, %s\n", indent, errExpr)
}

func (e *bridgeEmitter) emitProxyZeroReturn(ref *irpb.TypeRef, indent string) {
	fmt.Fprintf(&e.body, "%svar _zero %s\n", indent, e.goTypeExpr(ref))
	fmt.Fprintf(&e.body, "%sreturn _zero\n", indent)
}

func (e *bridgeEmitter) emitProxyFailReturn(m *irpb.Function, errExpr, indent string) {
	if m.ReturnsError {
		if strings.HasPrefix(errExpr, "errors.") {
			e.stdImports["errors"] = true
		}
		e.emitProxyErrReturn(m, errExpr, indent)
		return
	}
	e.emitProxyZeroReturn(m.ReturnType, indent)
}

func (e *bridgeEmitter) emitProxyValReturn(m *irpb.Function, valExpr, indent string) {
	if m.ReturnsError {
		fmt.Fprintf(&e.body, "%sreturn %s, nil\n", indent, valExpr)
		return
	}
	fmt.Fprintf(&e.body, "%sreturn %s\n", indent, valExpr)
}
