package main

import (
	"cmp"
	"fmt"
	"slices"
	"strings"

	irpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/gobind"
)

type proxyCallArgs struct {
	arg0Expr    string
	argsPtrExpr string
	argsLenExpr string
	releaseStmt string
	handleVars  []string
}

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
	e.usesRT = true
	e.stdImports["runtime"] = true
	proxyName := fmt.Sprintf("gobindProxy_%d_%s", pkgIdx, iface.GoName)
	ifaceType := e.pkgAlias(pkgPath) + "." + iface.GoName

	fmt.Fprintf(&e.body, "type %s struct {\n\thandle int64\n}\n\n", proxyName)
	fmt.Fprintf(&e.body, "var _ %s = (*%s)(nil)\n\n", ifaceType, proxyName)
	fmt.Fprintf(&e.body, "func newGobindProxy_%d_%s(h int64) *%s {\n", pkgIdx, iface.GoName, proxyName)
	fmt.Fprintf(&e.body, "\tp := &%s{handle: h}\n", proxyName)
	e.body.WriteString("\truntime.AddCleanup(p, gobindrt.DropKotlinHandle, h)\n")
	e.body.WriteString("\treturn p\n}\n\n")

	methods := e.flattenInterfaceMethods(typeKey{importPath: pkgPath, name: iface.GoName})
	for _, m := range methods {
		if m.HasContext {
			e.emitProxyAsyncMethod(proxyName, m)
		} else {
			e.emitProxySyncMethod(proxyName, iface.GoName, m)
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

func (e *bridgeEmitter) emitProxyEncodeParams(m *irpb.Function) proxyCallArgs {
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
		return proxyCallArgs{arg0Expr: "0", argsPtrExpr: "nil", argsLenExpr: "0"}
	}
	if len(m.Params) == 1 {
		p0 := m.Params[0].Type
		if isScalarType(p0) {
			switch k := p0.Kind.(type) {
			case *irpb.TypeRef_Primitive:
				arg0Expr := e.emitScalarInt64(k.Primitive, "_p0", "_arg0", "\t")
				return proxyCallArgs{arg0Expr: arg0Expr, argsPtrExpr: "nil", argsLenExpr: "0"}
			case *irpb.TypeRef_Handle, *irpb.TypeRef_Iface:
				e.body.WriteString("\t_h0 := gobindrt.PutHandle(_p0)\n")
				return proxyCallArgs{
					arg0Expr:    "_h0",
					argsPtrExpr: "nil",
					argsLenExpr: "0",
					handleVars:  []string{"_h0"},
				}
			}
		}
		if isPrimitive(p0, irpb.Primitive_STRING) {
			e.stdImports["unsafe"] = true
			e.body.WriteString("\tvar _argsPtr unsafe.Pointer\n\tif len(_p0) > 0 {\n\t\t_argsPtr = unsafe.Pointer(unsafe.StringData(_p0))\n\t}\n")
			return proxyCallArgs{arg0Expr: "0", argsPtrExpr: "_argsPtr", argsLenExpr: "int32(len(_p0))"}
		}
		if isPrimitive(p0, irpb.Primitive_BYTES) {
			e.stdImports["unsafe"] = true
			e.body.WriteString("\tvar _argsPtr unsafe.Pointer\n\tif len(_p0) > 0 {\n\t\t_argsPtr = unsafe.Pointer(unsafe.SliceData(_p0))\n\t}\n")
			return proxyCallArgs{arg0Expr: "0", argsPtrExpr: "_argsPtr", argsLenExpr: "int32(len(_p0))"}
		}
	}

	var handleVars []string
	e.body.WriteString("\t_w, _relW := gobindrt.AcquireWriter()\n")
	for i, p := range m.Params {
		switch p.Type.Kind.(type) {
		case *irpb.TypeRef_Handle, *irpb.TypeRef_Iface:
			hVar := fmt.Sprintf("_h%d", i)
			fmt.Fprintf(&e.body, "\t%s := gobindrt.PutHandle(_p%d)\n", hVar, i)
			fmt.Fprintf(&e.body, "\t_w.WriteInt64(%s)\n", hVar)
			handleVars = append(handleVars, hVar)
		default:
			e.emitWireWrite("_w", fmt.Sprintf("_p%d", i), p.Type)
		}
	}
	return proxyCallArgs{
		arg0Expr:    "0",
		argsPtrExpr: "_w.Ptr()",
		argsLenExpr: "_w.Len()",
		releaseStmt: "_relW()",
		handleVars:  handleVars,
	}
}

func (e *bridgeEmitter) emitProxySyncMethod(proxyName, ifaceName string, m *irpb.Function) {
	e.emitProxyMethodSig(proxyName, m)
	callArgs := e.emitProxyEncodeParams(m)

	var errMsgExpr string
	switch {
	case m.ReturnType == nil:
		fmt.Fprintf(
			&e.body,
			"\t_status, _, _errMsg := gobindrt.InvokeKotlinSyncScalar(%d, _p.handle, %s, %s, %s)\n",
			m.MethodId, callArgs.arg0Expr, callArgs.argsPtrExpr, callArgs.argsLenExpr,
		)
		errMsgExpr = "_errMsg"
	case isScalarType(m.ReturnType):
		fmt.Fprintf(
			&e.body,
			"\t_status, _scalar, _errMsg := gobindrt.InvokeKotlinSyncScalar(%d, _p.handle, %s, %s, %s)\n",
			m.MethodId, callArgs.arg0Expr, callArgs.argsPtrExpr, callArgs.argsLenExpr,
		)
		errMsgExpr = "_errMsg"
	case isPrimitive(m.ReturnType, irpb.Primitive_STRING):
		fmt.Fprintf(
			&e.body,
			"\t_status, _str := gobindrt.InvokeKotlinSyncString(%d, _p.handle, %s, %s, %s)\n",
			m.MethodId, callArgs.arg0Expr, callArgs.argsPtrExpr, callArgs.argsLenExpr,
		)
		errMsgExpr = "_str"
	default:
		fmt.Fprintf(
			&e.body,
			"\t_status, _data := gobindrt.InvokeKotlinSyncBytes(%d, _p.handle, %s, %s, %s)\n",
			m.MethodId, callArgs.arg0Expr, callArgs.argsPtrExpr, callArgs.argsLenExpr,
		)
		errMsgExpr = "string(_data)"
	}

	if callArgs.releaseStmt != "" {
		fmt.Fprintf(&e.body, "\t%s\n", callArgs.releaseStmt)
	}
	e.body.WriteString("\truntime.KeepAlive(_p)\n")
	e.body.WriteString("\tif _status != gobindrt.StatusOK {\n")
	for _, hVar := range callArgs.handleVars {
		fmt.Fprintf(&e.body, "\t\tgobindrt.ReleaseHandle(%s)\n", hVar)
	}
	fmt.Fprintf(&e.body, "\t\t_msg := %s\n\t\tif _msg == \"\" {\n\t\t\t_msg = \"kotlin callback failed\"\n\t\t}\n", errMsgExpr)
	if m.ReturnsError {
		e.stdImports["errors"] = true
		e.emitProxyErrReturn(m, "errors.New(_msg)", "\t\t")
	} else {
		fmt.Fprintf(&e.body, "\t\tpanic(\"gobind: uncaught exception in Kotlin callback %s.%s: \" + _msg)\n", ifaceName, m.GoName)
	}
	e.body.WriteString("\t}\n")

	if m.ReturnType == nil {
		if m.ReturnsError {
			e.body.WriteString("\treturn nil\n")
		}
		e.body.WriteString("}\n\n")
		return
	}
	e.emitProxySyncDecodeReturn(m)
	e.body.WriteString("}\n\n")
}

func (e *bridgeEmitter) emitProxySyncDecodeReturn(m *irpb.Function) {
	switch k := m.ReturnType.Kind.(type) {
	case *irpb.TypeRef_Primitive:
		switch k.Primitive {
		case irpb.Primitive_STRING:
			e.emitProxyValReturn(m, "_str", "\t")
		case irpb.Primitive_BYTES:
			e.emitProxyValReturn(m, "gobindrt.NonNilBytes(_data)", "\t")
		default:
			e.emitProxyValReturn(m, e.decodeScalarExpr(k.Primitive, "_scalar"), "\t")
		}
	case *irpb.TypeRef_Record:
		e.body.WriteString("\t_r := gobindrt.NewReader(_data)\n")
		fmt.Fprintf(&e.body, "\t_val, _err := gobindReadRecord_%s(&_r)\n", e.recordSuffix(k.Record))
		e.body.WriteString("\tif _err != nil {\n")
		if m.ReturnsError {
			e.emitProxyErrReturn(m, "_err", "\t\t")
		} else {
			e.body.WriteString("\t\tpanic(_err.Error())\n")
		}
		e.body.WriteString("\t}\n")
		e.emitProxyValReturn(m, "_val", "\t")
	case *irpb.TypeRef_Slice:
		e.body.WriteString("\t_r := gobindrt.NewReader(_data)\n")
		fmt.Fprintf(&e.body, "\t_val, _err := gobindReadSlice_%s(&_r)\n", e.sliceSuffix(k.Slice))
		e.body.WriteString("\tif _err != nil {\n")
		if m.ReturnsError {
			e.emitProxyErrReturn(m, "_err", "\t\t")
		} else {
			e.body.WriteString("\t\tpanic(_err.Error())\n")
		}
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
	callArgs := e.emitProxyEncodeParams(m)

	e.body.WriteString("\t_cbID, _ch := gobindrt.RegisterCb()\n")
	fmt.Fprintf(
		&e.body,
		"\t_invokeErr := gobindrt.InvokeKotlinAsync(_cbID, %d, _p.handle, %s, %s, %s)\n",
		m.MethodId, callArgs.arg0Expr, callArgs.argsPtrExpr, callArgs.argsLenExpr,
	)
	if callArgs.releaseStmt != "" {
		fmt.Fprintf(&e.body, "\t%s\n", callArgs.releaseStmt)
	}
	e.body.WriteString("\truntime.KeepAlive(_p)\n")
	e.body.WriteString("\tif _invokeErr != nil {\n")
	for _, hVar := range callArgs.handleVars {
		fmt.Fprintf(&e.body, "\t\tgobindrt.ReleaseHandle(%s)\n", hVar)
	}
	e.body.WriteString("\t\tgobindrt.RemoveCb(_cbID)\n")
	e.emitProxyErrReturn(m, "_invokeErr", "\t\t")
	e.body.WriteString("\t}\n")
	e.body.WriteString("\tvar _res gobindrt.CbResult\n")
	e.body.WriteString("\tselect {\n")
	e.body.WriteString("\tcase _res = <-_ch:\n")
	e.body.WriteString("\tcase <-_ctx.Done():\n")
	e.body.WriteString("\t\tgobindrt.CancelKotlin(_cbID)\n")
	e.body.WriteString("\t\t_res = <-_ch\n")
	e.body.WriteString("\t}\n")
	e.body.WriteString("\tswitch _res.Status {\n")
	e.body.WriteString("\tcase gobindrt.StatusOK:\n")
	e.emitProxyAsyncDecodeReturn(m)
	e.body.WriteString("\tcase gobindrt.StatusCanceled:\n")
	e.body.WriteString("\t\tif _ctx.Err() != nil {\n")
	e.emitProxyErrReturn(m, "_ctx.Err()", "\t\t\t")
	e.body.WriteString("\t\t}\n")
	e.emitProxyErrReturn(m, "context.Canceled", "\t\t")
	e.body.WriteString("\tdefault:\n")
	e.body.WriteString("\t\t_msg := string(_res.Data)\n\t\tif _msg == \"\" {\n\t\t\t_msg = \"kotlin callback failed\"\n\t\t}\n")
	e.emitProxyErrReturn(m, "errors.New(_msg)", "\t\t")
	e.body.WriteString("\t}\n}\n\n")
}

func (e *bridgeEmitter) emitProxyAsyncDecodeReturn(m *irpb.Function) {
	if m.ReturnType == nil {
		e.body.WriteString("\t\treturn nil\n")
		return
	}
	switch k := m.ReturnType.Kind.(type) {
	case *irpb.TypeRef_Primitive:
		switch k.Primitive {
		case irpb.Primitive_STRING:
			e.body.WriteString("\t\treturn string(_res.Data), nil\n")
		case irpb.Primitive_BYTES:
			e.body.WriteString("\t\treturn gobindrt.NonNilBytes(_res.Data), nil\n")
		default:
			fmt.Fprintf(&e.body, "\t\treturn %s, nil\n", e.decodeScalarExpr(k.Primitive, "_res.Scalar"))
		}
	case *irpb.TypeRef_Handle:
		e.body.WriteString("\t\t_h := _res.Scalar\n")
		e.emitProxyTakeHandle(m, k.Handle, "\t\t")
	case *irpb.TypeRef_Iface:
		e.body.WriteString("\t\t_h := _res.Scalar\n")
		e.emitProxyWrapIface(m, k.Iface, "\t\t")
	case *irpb.TypeRef_Record:
		e.body.WriteString("\t\t_r := gobindrt.NewReader(_res.Data)\n")
		fmt.Fprintf(&e.body, "\t\t_val, _err := gobindReadRecord_%s(&_r)\n", e.recordSuffix(k.Record))
		e.body.WriteString("\t\tif _err != nil {\n")
		e.emitProxyErrReturn(m, "_err", "\t\t\t")
		e.body.WriteString("\t\t}\n")
		e.body.WriteString("\t\treturn _val, nil\n")
	case *irpb.TypeRef_Slice:
		e.body.WriteString("\t\t_r := gobindrt.NewReader(_res.Data)\n")
		fmt.Fprintf(&e.body, "\t\t_val, _err := gobindReadSlice_%s(&_r)\n", e.sliceSuffix(k.Slice))
		e.body.WriteString("\t\tif _err != nil {\n")
		e.emitProxyErrReturn(m, "_err", "\t\t\t")
		e.body.WriteString("\t\t}\n")
		e.body.WriteString("\t\treturn _val, nil\n")
	}
}

func (e *bridgeEmitter) decodeScalarExpr(prim irpb.Primitive, scalarExpr string) string {
	switch prim {
	case irpb.Primitive_BOOL:
		return scalarExpr + " != 0"
	case irpb.Primitive_INT32:
		return fmt.Sprintf("int32(%s)", scalarExpr)
	case irpb.Primitive_UINT32:
		return fmt.Sprintf("uint32(%s)", scalarExpr)
	case irpb.Primitive_INT64:
		return scalarExpr
	case irpb.Primitive_UINT64:
		return fmt.Sprintf("uint64(%s)", scalarExpr)
	case irpb.Primitive_FLOAT32:
		e.stdImports["math"] = true
		return fmt.Sprintf("math.Float32frombits(uint32(%s))", scalarExpr)
	case irpb.Primitive_FLOAT64:
		e.stdImports["math"] = true
		return fmt.Sprintf("math.Float64frombits(uint64(%s))", scalarExpr)
	default:
		panic(fmt.Sprintf("not a scalar primitive: %v", prim))
	}
}

func (e *bridgeEmitter) emitProxyTakeHandle(m *irpb.Function, tn *irpb.TypeName, indent string) {
	fmt.Fprintf(&e.body, "%s_raw, _ok := gobindrt.TakeHandle(_h)\n", indent)
	fmt.Fprintf(&e.body, "%sif !_ok {\n", indent)
	e.emitProxyFailMsg(m, "gobind: invalid handle returned from kotlin", indent+"\t")
	fmt.Fprintf(&e.body, "%s}\n", indent)
	fmt.Fprintf(&e.body, "%s_val, _tok := _raw.(*%s.%s)\n", indent, e.pkgAlias(tn.GoImportPath), tn.GoName)
	fmt.Fprintf(&e.body, "%sif !_tok {\n", indent)
	e.emitProxyFailMsg(m, "gobind: handle type mismatch returned from kotlin", indent+"\t")
	fmt.Fprintf(&e.body, "%s}\n", indent)
	e.emitProxyValReturn(m, "_val", indent)
}

func (e *bridgeEmitter) emitProxyWrapIface(m *irpb.Function, tn *irpb.TypeName, indent string) {
	fmt.Fprintf(&e.body, "%sif _h == 0 {\n", indent)
	e.emitProxyFailMsg(m, "gobind: nil interface handle returned from kotlin", indent+"\t")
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

func (e *bridgeEmitter) emitProxyFailMsg(m *irpb.Function, msg, indent string) {
	if m.ReturnsError {
		e.stdImports["errors"] = true
		e.emitProxyErrReturn(m, fmt.Sprintf("errors.New(%q)", msg), indent)
		return
	}
	fmt.Fprintf(&e.body, "%spanic(%q)\n", indent, msg)
}

func (e *bridgeEmitter) emitProxyValReturn(m *irpb.Function, valExpr, indent string) {
	if m.ReturnsError {
		fmt.Fprintf(&e.body, "%sreturn %s, nil\n", indent, valExpr)
		return
	}
	fmt.Fprintf(&e.body, "%sreturn %s\n", indent, valExpr)
}
