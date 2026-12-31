package main

import (
	"fmt"
	"go/ast"
	"go/token"
	"strings"
)

type symbolKind int

const (
	kindNone symbolKind = iota
	kindExport
	kindObject
	kindRecord
)

type methodKey struct {
	recvType string
	method   string
}

type bufferDirectives struct {
	directParams []string
	ownedParams  []string
	ownedReturn  bool
}

func (b bufferDirectives) empty() bool {
	return len(b.directParams) == 0 && len(b.ownedParams) == 0 && !b.ownedReturn
}

func (b bufferDirectives) firstDirective() string {
	if len(b.directParams) > 0 {
		return "//gobind:direct"
	}
	if len(b.ownedParams) > 0 || b.ownedReturn {
		return "//gobind:owned"
	}
	return ""
}

type declMeta struct {
	kind symbolKind
	doc  string
	bufferDirectives
	pos token.Pos
}

type pkgAnnotations struct {
	funcs     map[string]*declMeta
	types     map[string]*declMeta
	methods   map[methodKey]*declMeta
	ifaceDocs map[methodKey]string
	fieldDocs map[methodKey]string
}

func parsePackageAnnotations(fset *token.FileSet, files []*ast.File) (*pkgAnnotations, error) {
	ann := &pkgAnnotations{
		funcs:     map[string]*declMeta{},
		types:     map[string]*declMeta{},
		methods:   map[methodKey]*declMeta{},
		ifaceDocs: map[methodKey]string{},
		fieldDocs: map[methodKey]string{},
	}

	for _, file := range files {
		if err := scanFileAnnotations(fset, file, ann); err != nil {
			return nil, err
		}
	}
	return ann, nil
}

func scanFileAnnotations(fset *token.FileSet, file *ast.File, ann *pkgAnnotations) error {
	consumed := map[*ast.Comment]bool{}

	for _, decl := range file.Decls {
		switch d := decl.(type) {
		case *ast.FuncDecl:
			if err := scanFuncDecl(fset, d, consumed, ann); err != nil {
				return err
			}
		case *ast.GenDecl:
			if d.Tok != token.TYPE {
				continue
			}
			if err := scanTypeGenDecl(fset, d, consumed, ann); err != nil {
				return err
			}
		}
	}

	for _, group := range file.Comments {
		for _, c := range group.List {
			if consumed[c] {
				continue
			}
			if hasDirectivePrefix(c.Text) {
				pos := fset.Position(c.Pos())
				return fmt.Errorf("%s: misplaced or dangling gobind directive %q", pos, strings.TrimSpace(c.Text))
			}
		}
	}
	return nil
}

func scanFuncDecl(
	fset *token.FileSet,
	decl *ast.FuncDecl,
	consumed map[*ast.Comment]bool,
	ann *pkgAnnotations,
) error {
	parsed, err := parseCommentGroup(fset, decl.Doc, consumed)
	if err != nil {
		return err
	}

	if decl.Recv == nil {
		if parsed.kind == kindNone && parsed.empty() {
			return nil
		}
		if !ast.IsExported(decl.Name.Name) {
			return fmt.Errorf("%s: gobind directive on unexported function %s", fset.Position(decl.Pos()), decl.Name.Name)
		}
		if parsed.kind != kindExport {
			return fmt.Errorf("%s: function %s must be annotated with //gobind:export", fset.Position(decl.Pos()), decl.Name.Name)
		}
		ann.funcs[decl.Name.Name] = &declMeta{
			kind:             kindExport,
			doc:              parsed.doc,
			bufferDirectives: parsed.bufferDirectives,
			pos:              decl.Pos(),
		}
		return nil
	}

	recvName := receiverTypeName(decl.Recv)
	if recvName == "" {
		if parsed.kind != kindNone || !parsed.empty() {
			return fmt.Errorf("%s: unsupported receiver on method %s", fset.Position(decl.Pos()), decl.Name.Name)
		}
		return nil
	}

	if parsed.kind != kindNone {
		return fmt.Errorf(
			"%s: method %s.%s cannot carry //gobind:%s (annotate the receiver type with //gobind:object instead)",
			fset.Position(decl.Pos()),
			recvName,
			decl.Name.Name,
			kindName(parsed.kind),
		)
	}
	if !parsed.empty() && !ast.IsExported(decl.Name.Name) {
		return fmt.Errorf(
			"%s: %s on unexported method %s.%s",
			fset.Position(decl.Pos()),
			parsed.firstDirective(),
			recvName,
			decl.Name.Name,
		)
	}
	key := methodKey{recvType: recvName, method: decl.Name.Name}
	if parsed.doc != "" || !parsed.empty() {
		ann.methods[key] = &declMeta{
			doc:              parsed.doc,
			bufferDirectives: parsed.bufferDirectives,
			pos:              decl.Pos(),
		}
	}
	return nil
}

func scanTypeGenDecl(
	fset *token.FileSet,
	decl *ast.GenDecl,
	consumed map[*ast.Comment]bool,
	ann *pkgAnnotations,
) error {
	if len(decl.Specs) > 1 {
		groupParsed, err := parseCommentGroup(fset, decl.Doc, consumed)
		if err != nil {
			return err
		}
		if groupParsed.kind != kindNone || !groupParsed.empty() {
			return fmt.Errorf(
				"%s: attach //gobind:* directives directly to individual types inside a grouped type block",
				fset.Position(decl.Pos()),
			)
		}
	}

	for _, rawSpec := range decl.Specs {
		spec, ok := rawSpec.(*ast.TypeSpec)
		if !ok {
			continue
		}
		var docGroups []*ast.CommentGroup
		if len(decl.Specs) == 1 && decl.Doc != nil {
			docGroups = append(docGroups, decl.Doc)
		}
		if spec.Doc != nil {
			docGroups = append(docGroups, spec.Doc)
		}

		parsed, err := parseCommentGroups(fset, docGroups, consumed)
		if err != nil {
			return err
		}
		if !parsed.empty() {
			return fmt.Errorf(
				"%s: %s is only valid on functions and methods, not type %s",
				fset.Position(spec.Pos()),
				parsed.firstDirective(),
				spec.Name.Name,
			)
		}
		if parsed.kind != kindNone {
			if !ast.IsExported(spec.Name.Name) {
				return fmt.Errorf("%s: gobind directive on unexported type %s", fset.Position(spec.Pos()), spec.Name.Name)
			}
			ann.types[spec.Name.Name] = &declMeta{
				kind: parsed.kind,
				doc:  parsed.doc,
				pos:  spec.Pos(),
			}
		}

		if err := scanTypeBodyDocs(fset, spec, consumed, ann); err != nil {
			return err
		}
	}
	return nil
}

func scanTypeBodyDocs(
	fset *token.FileSet,
	spec *ast.TypeSpec,
	consumed map[*ast.Comment]bool,
	ann *pkgAnnotations,
) error {
	switch t := spec.Type.(type) {
	case *ast.InterfaceType:
		if t.Methods == nil {
			return nil
		}
		for _, field := range t.Methods.List {
			parsed, err := parseCommentGroup(fset, field.Doc, consumed)
			if err != nil {
				return err
			}
			if parsed.kind != kindNone || !parsed.empty() {
				return fmt.Errorf(
					"%s: gobind directives are not allowed on interface member of %s",
					fset.Position(field.Pos()),
					spec.Name.Name,
				)
			}
			for _, name := range field.Names {
				if parsed.doc != "" {
					ann.ifaceDocs[methodKey{recvType: spec.Name.Name, method: name.Name}] = parsed.doc
				}
			}
		}
	case *ast.StructType:
		if t.Fields == nil {
			return nil
		}
		for _, field := range t.Fields.List {
			parsed, err := parseCommentGroup(fset, field.Doc, consumed)
			if err != nil {
				return err
			}
			if parsed.kind != kindNone || !parsed.empty() {
				return fmt.Errorf(
					"%s: gobind directives are not allowed on struct field of %s",
					fset.Position(field.Pos()),
					spec.Name.Name,
				)
			}
			for _, name := range field.Names {
				if parsed.doc != "" {
					ann.fieldDocs[methodKey{recvType: spec.Name.Name, method: name.Name}] = parsed.doc
				}
			}
		}
	}
	return nil
}

type parsedComments struct {
	kind symbolKind
	doc  string
	bufferDirectives
}

func parseCommentGroup(
	fset *token.FileSet,
	group *ast.CommentGroup,
	consumed map[*ast.Comment]bool,
) (parsedComments, error) {
	if group == nil {
		return parsedComments{}, nil
	}
	return parseCommentGroups(fset, []*ast.CommentGroup{group}, consumed)
}

func parseCommentGroups(
	fset *token.FileSet,
	groups []*ast.CommentGroup,
	consumed map[*ast.Comment]bool,
) (parsedComments, error) {
	var out parsedComments
	var docLines []string

	for _, group := range groups {
		if group == nil {
			continue
		}
		for _, c := range group.List {
			text := strings.TrimSpace(c.Text)
			if hasDirectivePrefix(text) {
				consumed[c] = true
				if err := applyDirective(fset.Position(c.Pos()), text, &out); err != nil {
					return parsedComments{}, err
				}
				continue
			}
			if line, ok := cleanDocLine(text); ok {
				docLines = append(docLines, line)
			}
		}
	}
	out.doc = strings.TrimSpace(strings.Join(docLines, "\n"))
	return out, nil
}

func hasDirectivePrefix(comment string) bool {
	trimmed := strings.TrimSpace(comment)
	return strings.HasPrefix(trimmed, "//gobind:")
}

func applyDirective(pos token.Position, raw string, out *parsedComments) error {
	body := strings.TrimPrefix(raw, "//gobind:")
	fields := strings.Fields(body)
	if len(fields) == 0 {
		return fmt.Errorf("%s: empty gobind directive %q", pos, raw)
	}

	switch fields[0] {
	case "export":
		if len(fields) != 1 {
			return fmt.Errorf("%s: //gobind:export takes no arguments", pos)
		}
		return setSymbolKind(pos, out, kindExport)
	case "object":
		if len(fields) != 1 {
			return fmt.Errorf("%s: //gobind:object takes no arguments", pos)
		}
		return setSymbolKind(pos, out, kindObject)
	case "record":
		if len(fields) != 1 {
			return fmt.Errorf("%s: //gobind:record takes no arguments", pos)
		}
		return setSymbolKind(pos, out, kindRecord)
	case "direct":
		if len(fields) != 2 {
			return fmt.Errorf("%s: //gobind:direct expects exactly one parameter name", pos)
		}
		out.directParams = append(out.directParams, fields[1])
		return nil
	case "owned":
		if len(fields) != 2 {
			return fmt.Errorf("%s: //gobind:owned expects a parameter name or \"return\"", pos)
		}
		if fields[1] == "return" {
			if out.ownedReturn {
				return fmt.Errorf("%s: duplicate //gobind:owned return", pos)
			}
			out.ownedReturn = true
			return nil
		}
		out.ownedParams = append(out.ownedParams, fields[1])
		return nil
	default:
		return fmt.Errorf("%s: unknown gobind directive %q", pos, raw)
	}
}

func setSymbolKind(pos token.Position, out *parsedComments, kind symbolKind) error {
	if out.kind != kindNone {
		return fmt.Errorf("%s: conflicting or duplicate gobind directive //gobind:%s", pos, kindName(kind))
	}
	out.kind = kind
	return nil
}

func kindName(k symbolKind) string {
	switch k {
	case kindExport:
		return "export"
	case kindObject:
		return "object"
	case kindRecord:
		return "record"
	default:
		return "none"
	}
}

func cleanDocLine(raw string) (string, bool) {
	if !strings.HasPrefix(raw, "//") {
		return "", false
	}
	line := strings.TrimPrefix(raw, "//")
	if strings.HasPrefix(line, "go:") || strings.HasPrefix(line, "nolint") {
		return "", false
	}
	return strings.TrimPrefix(line, " "), true
}

func receiverTypeName(recv *ast.FieldList) string {
	if recv == nil || len(recv.List) != 1 {
		return ""
	}
	expr := recv.List[0].Type
	if star, ok := expr.(*ast.StarExpr); ok {
		expr = star.X
	}
	switch t := expr.(type) {
	case *ast.Ident:
		return t.Name
	case *ast.IndexExpr:
		if id, ok := t.X.(*ast.Ident); ok {
			return id.Name
		}
	case *ast.IndexListExpr:
		if id, ok := t.X.(*ast.Ident); ok {
			return id.Name
		}
	}
	return ""
}
