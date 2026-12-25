package main

import (
	"fmt"
	"strings"

	irpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/gobind"
)

func (e *bridgeEmitter) sliceSuffix(elem *irpb.TypeRef) string {
	switch k := elem.Kind.(type) {
	case *irpb.TypeRef_Primitive:
		return "p_" + strings.ToLower(k.Primitive.String())
	case *irpb.TypeRef_Record:
		return "r_" + e.recordSuffix(k.Record)
	case *irpb.TypeRef_Slice:
		return "s_" + e.sliceSuffix(k.Slice)
	default:
		panic(fmt.Sprintf("unsupported slice element TypeRef %T", elem.Kind))
	}
}

func (e *bridgeEmitter) collectSlices() {
	var visit func(ref *irpb.TypeRef)
	visit = func(ref *irpb.TypeRef) {
		if ref == nil {
			return
		}
		if k, ok := ref.Kind.(*irpb.TypeRef_Slice); ok {
			visit(k.Slice)
			suffix := e.sliceSuffix(k.Slice)
			if _, seen := e.sliceElems[suffix]; !seen {
				e.sliceElems[suffix] = k.Slice
				e.sliceOrder = append(e.sliceOrder, suffix)
			}
		}
	}
	visitFn := func(fn *irpb.Function) {
		for _, p := range fn.Params {
			visit(p.Type)
		}
		visit(fn.ReturnType)
	}
	for _, pkg := range e.mod.Packages {
		for _, rec := range pkg.Records {
			for _, f := range rec.Fields {
				visit(f.Type)
			}
		}
		for _, fn := range pkg.Functions {
			visitFn(fn)
		}
		for _, h := range pkg.Handles {
			for _, m := range h.Methods {
				visitFn(m)
			}
		}
		for _, iface := range pkg.Interfaces {
			for _, m := range iface.Methods {
				visitFn(m)
			}
		}
	}
}

func (e *bridgeEmitter) emitSliceCodecs() {
	for _, suffix := range e.sliceOrder {
		elem := e.sliceElems[suffix]
		e.emitSliceWriter(suffix, elem)
		e.emitSliceReader(suffix, elem)
	}
}

func (e *bridgeEmitter) emitSliceWriter(suffix string, elem *irpb.TypeRef) {
	e.usesRT = true
	elemType := e.goTypeExpr(elem)
	fmt.Fprintf(&e.body, "func gobindWriteSlice_%s(w *gobindrt.Writer, v []%s) {\n", suffix, elemType)
	e.body.WriteString("\tw.WriteInt32(int32(len(v)))\n")
	e.body.WriteString("\tfor _, _el := range v {\n")
	e.emitWireWrite("w", "_el", elem)
	e.body.WriteString("\t}\n}\n\n")
}

func (e *bridgeEmitter) emitSliceReader(suffix string, elem *irpb.TypeRef) {
	e.usesRT = true
	elemType := e.goTypeExpr(elem)
	fmt.Fprintf(&e.body, "func gobindReadSlice_%s(r *gobindrt.Reader) ([]%s, error) {\n", suffix, elemType)
	e.body.WriteString("\t_n, _err := r.ReadSliceLen()\n")
	e.body.WriteString("\tif _err != nil {\n\t\treturn nil, _err\n\t}\n")
	fmt.Fprintf(&e.body, "\tif _n == 0 {\n\t\treturn []%s{}, nil\n\t}\n", elemType)
	e.body.WriteString("\t_cap := _n\n\tif _rem := r.Remaining(); _cap > _rem {\n\t\t_cap = _rem\n\t}\n")
	fmt.Fprintf(&e.body, "\t_out := make([]%s, 0, _cap)\n", elemType)
	e.body.WriteString("\tfor range _n {\n")
	fmt.Fprintf(&e.body, "\t\t_el, _err := %s\n", e.wireReadExpr("r", elem))
	e.body.WriteString("\t\tif _err != nil {\n\t\t\treturn nil, _err\n\t\t}\n")
	e.body.WriteString("\t\t_out = append(_out, _el)\n\t}\n")
	e.body.WriteString("\treturn _out, nil\n}\n\n")
}

func (e *bridgeEmitter) emitRecordCodecs() {
	for pkgIdx, pkg := range e.mod.Packages {
		for _, rec := range pkg.Records {
			e.emitRecordWriter(pkgIdx, pkg.GoImportPath, rec)
			e.emitRecordReader(pkgIdx, pkg.GoImportPath, rec)
		}
	}
}

func (e *bridgeEmitter) emitRecordWriter(pkgIdx int, pkgPath string, rec *irpb.Record) {
	e.usesRT = true
	goType := e.pkgAlias(pkgPath) + "." + rec.GoName
	if len(rec.Fields) == 0 {
		fmt.Fprintf(&e.body, "func gobindWriteRecord_%d_%s(_ *gobindrt.Writer, _ %s) {}\n\n", pkgIdx, rec.GoName, goType)
		return
	}
	fmt.Fprintf(&e.body, "func gobindWriteRecord_%d_%s(w *gobindrt.Writer, v %s) {\n", pkgIdx, rec.GoName, goType)
	for _, f := range rec.Fields {
		e.emitWireWrite("w", "v."+f.GoName, f.Type)
	}
	e.body.WriteString("}\n\n")
}

func (e *bridgeEmitter) emitRecordReader(pkgIdx int, pkgPath string, rec *irpb.Record) {
	e.usesRT = true
	goType := e.pkgAlias(pkgPath) + "." + rec.GoName
	if len(rec.Fields) == 0 {
		fmt.Fprintf(&e.body, "func gobindReadRecord_%d_%s(_ *gobindrt.Reader) (%s, error) {\n\treturn %s{}, nil\n}\n\n", pkgIdx, rec.GoName, goType, goType)
		return
	}
	fmt.Fprintf(&e.body, "func gobindReadRecord_%d_%s(r *gobindrt.Reader) (%s, error) {\n", pkgIdx, rec.GoName, goType)
	fmt.Fprintf(&e.body, "\tvar out %s\n\tvar err error\n", goType)
	for _, f := range rec.Fields {
		fmt.Fprintf(&e.body, "\tout.%s, err = %s\n", f.GoName, e.wireReadExpr("r", f.Type))
		fmt.Fprintf(&e.body, "\tif err != nil {\n\t\treturn %s{}, err\n\t}\n", goType)
	}
	e.body.WriteString("\treturn out, nil\n}\n\n")
}
