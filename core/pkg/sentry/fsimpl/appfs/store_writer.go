//go:build linux || android

package appfs

import (
	"context"
	"database/sql"
	"errors"
)

// writeConnection keeps transaction statements bound to one SQLite connection.
// store.writeMu serializes its use; SQLite permits only one active writer.
type writeConnection struct {
	conn       *sql.Conn
	statements map[string]*sql.Stmt
}

func (c *writeConnection) statement(query string) (*sql.Stmt, error) {
	if statement := c.statements[query]; statement != nil {
		return statement, nil
	}
	statement, err := c.conn.PrepareContext(context.Background(), query)
	if err != nil {
		return nil, err
	}
	if c.statements == nil {
		c.statements = make(map[string]*sql.Stmt)
	}
	c.statements[query] = statement
	return statement, nil
}

func (c *writeConnection) exec(query string, args ...any) (sql.Result, error) {
	statement, err := c.statement(query)
	if err != nil {
		return nil, err
	}
	return statement.ExecContext(context.Background(), args...)
}

func (c *writeConnection) scan(query string, args []any, values ...any) error {
	statement, err := c.statement(query)
	if err != nil {
		return err
	}
	return statement.QueryRowContext(context.Background(), args...).Scan(values...)
}

func (c *writeConnection) close() error {
	var failure error
	for _, statement := range c.statements {
		failure = errors.Join(failure, statement.Close())
	}
	return errors.Join(failure, c.conn.Close())
}
